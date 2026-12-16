//! Connector sequence persistence: a reloaded connector rejects a replayed offer.

#![allow(clippy::unwrap_used)]

use ciborium::Value;
use ed25519_dalek::{Signer, SigningKey};
use reyin_connect::cert::{CertRole, Certificate, RevocationList, key_id};
use reyin_connect::codec::canonical;
use reyin_connect::connector::{ConnectError, Connector, ConnectorConfig};
use reyin_connect::keys::{DeviceKeys, fingerprint};
use reyin_connect::payload::seal_payload;
use reyin_connect::policy::{LocalPolicy, ServerPolicy};
use reyin_connect::session::{Envelope, SignedCertificate, Welcome};
use reyin_connect::state::ConnectorState;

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

fn welcome(
    root: &SigningKey,
    signing: &SigningKey,
    connector_id: &str,
    now: i64,
) -> (Welcome, [u8; 64]) {
    let signing_cert = signed_cert(root, signing, CertRole::Signing, now);
    let crl = RevocationList {
        seq: 1,
        reset_epoch: 0,
        revoked_key_ids: Vec::new(),
        issued_at: now,
        next_update: now + 3600,
    };
    let crl_signature = root
        .sign(&canonical("reyin connect crl v1", crl.value()).unwrap())
        .to_bytes();
    let welcome = Welcome {
        signer_key_id: signing_cert.cert.key_id.clone(),
        nonce_c: [1u8; 32],
        connector_id: connector_id.to_string(),
        account: "acct".into(),
        session: "session".into(),
        heartbeat_s: 30,
        certs: vec![signing_cert],
        crl,
        crl_signature,
        newest_reset: None,
        policy: ServerPolicy {
            exposed: vec!["printer".into()],
            allow_raw: false,
            allow_native: false,
            allow_remote_settings: false,
            max_payload_mib: 64,
            require_confirm_reprint: false,
        },
        seq_base: 0,
        issued_at: now,
    };
    let signature = welcome.sign(signing).unwrap();
    (welcome, signature)
}

#[tokio::test]
async fn a_reloaded_connector_rejects_a_replayed_offer() {
    let now = 1_000;
    let root = SigningKey::from_bytes(&[1u8; 32]);
    let signing = SigningKey::from_bytes(&[2u8; 32]);
    let keys = DeviceKeys::random();
    let connector_id = fingerprint(&keys);
    let (welcome, signature) = welcome(&root, &signing, &connector_id, now);
    let dir = tempfile::tempdir().unwrap();
    let config = ConnectorConfig {
        relay_url: url::Url::parse("ws://127.0.0.1:1").unwrap(),
        root_key: root.verifying_key(),
        state_dir: dir.path().to_path_buf(),
        policy: LocalPolicy {
            exposed: vec!["printer".into()],
            ..LocalPolicy::default()
        },
    };
    let mut connector = Connector::open(config.clone(), keys.clone()).await.unwrap();
    connector
        .apply_welcome(&welcome, &signature, &[1u8; 32], now)
        .await
        .unwrap();
    let (ephemeral, sealed_key, sealed_payload, sha) =
        seal_payload(&keys.x25519_public(), &connector_id, &[9u8; 16], b"payload").unwrap();
    let body = Value::Map(vec![
        (
            Value::Text("printer_uid".into()),
            Value::Text("printer".into()),
        ),
        (Value::Text("kind".into()), Value::Text("raster".into())),
        (Value::Text("job_id".into()), Value::Text("job-1".into())),
        (Value::Text("dispatch".into()), Value::Bytes(vec![9u8; 16])),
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
            Value::Integer((now + 300).into()),
        ),
    ]);
    let mut envelope = Envelope {
        connector_id: connector_id.clone(),
        account: "acct".into(),
        kind: "job.offer".into(),
        key_id: key_id(&signing.verifying_key().to_bytes()),
        seq: 1,
        exp: now + 60,
        body,
        signature: [0u8; 64],
    };
    envelope.signature = envelope.signature(&signing).unwrap();
    connector.accept_offer(&envelope, now).await.unwrap();

    // The state directory is exclusively locked while a connector is open.
    drop(connector);
    let mut reloaded = Connector::open(config, keys).await.unwrap();
    let mut fresh = welcome.clone();
    fresh.crl.seq = 2;
    fresh.seq_base = 1;
    fresh.crl.issued_at = now + 10;
    fresh.crl.next_update = now + 3600;
    let fresh_sig = root
        .sign(&canonical("reyin connect crl v1", fresh.crl.value()).unwrap())
        .to_bytes();
    fresh.crl_signature = fresh_sig;
    let fresh_sig = fresh.sign(&signing).unwrap();
    reloaded
        .apply_welcome(&fresh, &fresh_sig, &[1u8; 32], now)
        .await
        .unwrap();
    assert_eq!(
        reloaded.accept_offer(&envelope, now).await,
        Err(ConnectError::Replay)
    );
    let state = ConnectorState::load(dir.path()).await.unwrap();
    assert_eq!(
        state
            .sequence
            .get(&key_id(&signing.verifying_key().to_bytes())),
        Some(&1)
    );
}
