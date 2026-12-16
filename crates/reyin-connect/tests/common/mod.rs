//! Shared fixtures for reyin-connect integration tests.
#![allow(dead_code)]

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ciborium::Value;
use ed25519_dalek::{Signer, SigningKey};
use reyin_connect::cert::{CertRole, Certificate, RevocationList, key_id};
use reyin_connect::codec::canonical;
use reyin_connect::keys::{DeviceKeys, fingerprint};
use reyin_connect::payload::seal_payload;
use reyin_connect::policy::{LocalPolicy, ServerPolicy};
use reyin_connect::session::{Envelope, SignedCertificate, Welcome};
use reyin_connect::wire::message_frame;
use reyin_sim::{Emulator, SimDevice, SimProvider};

/// Fixed test time.
pub const NOW: i64 = 1_000;

/// A relay key pair, a connector identity and helpers to sign fixtures.
pub struct Fixture {
    /// Relay root signing key.
    pub root: SigningKey,
    /// Relay signing key.
    pub signing: SigningKey,
    /// Relay status key.
    pub status: SigningKey,
    /// Connector identity.
    pub connector: DeviceKeys,
    /// Connector id (fingerprint of the connector identity).
    pub connector_id: String,
    /// Account id used by fixtures.
    pub account: String,
}

impl Fixture {
    /// Deterministic fixture keys; never use these outside tests.
    pub fn new() -> Self {
        let connector = DeviceKeys::from_bytes([11u8; 32], [12u8; 32]);
        Self {
            root: SigningKey::from_bytes(&[1u8; 32]),
            signing: SigningKey::from_bytes(&[2u8; 32]),
            status: SigningKey::from_bytes(&[3u8; 32]),
            connector_id: fingerprint(&connector),
            connector,
            account: "acct".into(),
        }
    }

    /// A root-signed certificate for one key.
    pub fn signed_cert(&self, signer: &SigningKey, role: CertRole, now: i64) -> SignedCertificate {
        let cert = Certificate {
            key_id: key_id(&signer.verifying_key().to_bytes()),
            role,
            pubkey: signer.verifying_key().to_bytes(),
            not_before: now - 10,
            not_after: now + 100_000,
        };
        let signature = self
            .root
            .sign(&canonical("reyin connect cert v1", cert.value()).unwrap())
            .to_bytes();
        SignedCertificate { cert, signature }
    }

    /// A revocation list signed by the status key.
    pub fn signed_crl(
        &self,
        seq: u64,
        issued_at: i64,
        next_update: i64,
        revoked: &[&str],
    ) -> (RevocationList, [u8; 64]) {
        let crl = RevocationList {
            seq,
            reset_epoch: 0,
            revoked_key_ids: revoked.iter().map(|id| (*id).to_string()).collect(),
            issued_at,
            next_update,
        };
        let signature = self
            .status
            .sign(&canonical("reyin connect crl v1", crl.value()).unwrap())
            .to_bytes();
        (crl, signature)
    }

    /// A fresh welcome for the connector.
    pub fn welcome(
        &self,
        nonce_c: [u8; 32],
        now: i64,
        policy: ServerPolicy,
    ) -> (Welcome, [u8; 64]) {
        self.welcome_with(nonce_c, now, policy, 0, 1, now, now + 3_600, &[])
    }

    /// A welcome with explicit CRL contents and sequence base.
    #[allow(clippy::too_many_arguments)]
    pub fn welcome_with(
        &self,
        nonce_c: [u8; 32],
        now: i64,
        policy: ServerPolicy,
        seq_base: u64,
        crl_seq: u64,
        crl_issued_at: i64,
        crl_next_update: i64,
        revoked: &[&str],
    ) -> (Welcome, [u8; 64]) {
        let signing_cert = self.signed_cert(&self.signing, CertRole::Signing, now);
        let status_cert = self.signed_cert(&self.status, CertRole::Status, now);
        let (crl, crl_signature) =
            self.signed_crl(crl_seq, crl_issued_at, crl_next_update, revoked);
        let welcome = Welcome {
            signer_key_id: signing_cert.cert.key_id.clone(),
            nonce_c,
            connector_id: self.connector_id.clone(),
            account: self.account.clone(),
            session: "session-1".into(),
            heartbeat_s: 30,
            certs: vec![signing_cert, status_cert],
            crl,
            crl_signature,
            newest_reset: None,
            policy,
            seq_base,
            issued_at: now,
        };
        let signature = welcome.sign(&self.signing).unwrap();
        (welcome, signature)
    }

    /// A signed server envelope.
    pub fn envelope(&self, kind: &str, body: Value, seq: u64, now: i64) -> Envelope {
        let mut envelope = Envelope {
            connector_id: self.connector_id.clone(),
            account: self.account.clone(),
            kind: kind.into(),
            key_id: key_id(&self.signing.verifying_key().to_bytes()),
            seq,
            exp: now + 60,
            body,
            signature: [0u8; 64],
        };
        envelope.signature = envelope.signature(&self.signing).unwrap();
        envelope
    }

    /// An encoded signed frame.
    pub fn frame(&self, envelope: &Envelope) -> Vec<u8> {
        reyin_connect::codec::encode(&message_frame(envelope)).unwrap()
    }

    /// A sealed offer body.
    #[allow(clippy::too_many_arguments)]
    pub fn offer_body(
        &self,
        plaintext: &[u8],
        printer_uid: &str,
        job_id: &str,
        kind: &str,
        expires_at: i64,
        extra: Vec<(Value, Value)>,
    ) -> Value {
        let dispatch = [9u8; 16];
        let (ephemeral, sealed_key, sealed_payload, sha) = seal_payload(
            &self.connector.x25519_public(),
            &self.connector_id,
            &dispatch,
            plaintext,
        )
        .unwrap();
        let mut entries = vec![
            (
                Value::Text("printer_uid".into()),
                Value::Text(printer_uid.to_string()),
            ),
            (Value::Text("kind".into()), Value::Text(kind.to_string())),
            (
                Value::Text("job_id".into()),
                Value::Text(job_id.to_string()),
            ),
            (
                Value::Text("dispatch".into()),
                Value::Bytes(dispatch.to_vec()),
            ),
            (
                Value::Text("ephemeral".into()),
                Value::Bytes(ephemeral.to_vec()),
            ),
            (Value::Text("sealed_key".into()), Value::Bytes(sealed_key)),
            (
                Value::Text("sealed_payload".into()),
                Value::Bytes(sealed_payload),
            ),
            (
                Value::Text("payload_sha256".into()),
                Value::Bytes(sha.to_vec()),
            ),
            (
                Value::Text("expires_at".into()),
                Value::Integer(expires_at.into()),
            ),
        ];
        entries.extend(extra);
        Value::Map(entries)
    }
}

/// Default local policy exposing one printer.
pub fn local_policy(printer_uid: &str) -> LocalPolicy {
    LocalPolicy {
        exposed: vec![printer_uid.to_string()],
        max_payload_mib: 64,
        ..LocalPolicy::default()
    }
}

/// Default server policy exposing one printer.
pub fn server_policy(printer_uid: &str) -> ServerPolicy {
    ServerPolicy {
        exposed: vec![printer_uid.to_string()],
        allow_raw: true,
        allow_native: true,
        allow_remote_settings: true,
        max_payload_mib: 64,
        require_confirm_reprint: false,
    }
}

/// A manager with one simulated ZPL printer.
pub async fn manager_with_printer(dir: &Path) -> (reyin::Manager, SimDevice, String) {
    let device = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "connect-test");
    let provider = SimProvider::new();
    provider.add(device.clone());
    let manager = reyin::Manager::builder()
        .data_dir(dir.join("manager"))
        .driver(Arc::new(reyin_driver_zpl::ZplDriver))
        .transport(Arc::new(provider))
        .build()
        .await
        .unwrap();
    let printers = manager.discover(Duration::from_millis(50)).await.unwrap();
    let printer_uid = printers[0].id.to_string();
    (manager, device, printer_uid)
}

/// The PNG payload stand-in used for now.
pub fn png() -> Vec<u8> {
    reyin_fixtures::input("gradient_400x300.png").to_vec()
}
