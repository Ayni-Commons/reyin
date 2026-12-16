//! Fake relay drives a raster payload through the connector onto the simulator.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use ciborium::Value;
use ed25519_dalek::{Signer, SigningKey};
use reyin_connect::cert::{CertRole, Certificate, RevocationList, key_id};
use reyin_connect::codec::canonical;
use reyin_connect::keys::DeviceKeys;
use reyin_connect::offer::JobOffer;
use reyin_connect::payload::seal_payload;
use reyin_connect::policy::{LocalPolicy, ServerPolicy};
use reyin_connect::session::{Envelope, Session, SignedCertificate, Welcome};
use reyin_connect::state::ConnectorState;
use reyin_sim::{Emulator, SimDevice, SimProvider};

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

fn welcome(root: &SigningKey, signing: &SigningKey, now: i64) -> (Welcome, [u8; 64]) {
    let cert = signed_cert(root, signing, CertRole::Signing, now);
    let status = signed_cert(root, signing, CertRole::Status, now);
    let crl = RevocationList {
        seq: 1,
        reset_epoch: 0,
        revoked_key_ids: Vec::new(),
        issued_at: now,
        next_update: now + 3600,
    };
    let crl_signature = signing
        .sign(&canonical("reyin connect crl v1", crl.value()).unwrap())
        .to_bytes();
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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fake_relay_prints_a_raster_job_on_the_simulator() {
    let now = 1_000;
    let root = SigningKey::from_bytes(&[1u8; 32]);
    let signing = SigningKey::from_bytes(&[2u8; 32]);
    let keys = DeviceKeys::random();
    let (welcome, welcome_sig) = welcome(&root, &signing, now);
    let mut session = Session::new(root.verifying_key(), "conn", ConnectorState::default());
    session
        .apply_welcome(&welcome, &welcome_sig, &[1u8; 32], now)
        .unwrap();

    let png = reyin_fixtures::input("gradient_400x300.png");
    let dispatch = [9u8; 16];
    let (ephemeral, sealed_key, sealed_payload, sha) =
        seal_payload(&keys.x25519_public(), "conn", &dispatch, &png).unwrap();
    let body = Value::Map(vec![
        (
            Value::Text("printer_uid".into()),
            Value::Text("printer".into()),
        ),
        (Value::Text("kind".into()), Value::Text("raster".into())),
        (Value::Text("job_id".into()), Value::Text("job-1".into())),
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
            Value::Integer((now + 300).into()),
        ),
    ]);
    let mut envelope = Envelope {
        connector_id: "conn".into(),
        account: "acct".into(),
        kind: "job.offer".into(),
        key_id: key_id(&signing.verifying_key().to_bytes()),
        seq: 1,
        exp: now + 60,
        body,
        signature: [0u8; 64],
    };
    envelope.signature = envelope.signature(&signing).unwrap();
    let body = session.accept(&envelope, now).unwrap();
    let offer = JobOffer::parse(&body).unwrap();

    let local = LocalPolicy {
        exposed: vec!["printer".into()],
        max_payload_mib: 64,
        ..LocalPolicy::default()
    };
    let effective = local.effective(&session.policy);
    offer.check_policy(&effective, now).unwrap();
    let document = offer.decrypt(&keys, "conn").unwrap();
    assert_eq!(document, png);

    let dir = tempfile::tempdir().unwrap();
    let device = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "fake-relay");
    let provider = SimProvider::new();
    provider.add(device.clone());
    let manager = reyin::Manager::builder()
        .data_dir(dir.path())
        .driver(Arc::new(reyin_driver_zpl::ZplDriver))
        .transport(Arc::new(provider))
        .build()
        .await
        .unwrap();
    let printers = manager.discover(Duration::from_millis(50)).await.unwrap();
    let printer = manager.printer(&printers[0].id).await.unwrap();
    let job = printer
        .submit(
            reyin::Document::Bytes {
                format: reyin::DocumentFormat::Png,
                data: document.into(),
            },
            reyin::PrintOptions {
                media_size: Some(reyin::MediaSize {
                    width: reyin::Um::from_mm(50),
                    length: Some(reyin::Um::from_mm(40)),
                }),
                ..reyin::PrintOptions::default()
            },
        )
        .await
        .unwrap();
    let info = job.wait().await.unwrap();
    assert_eq!(info.state, reyin::JobState::Completed);
    assert_eq!(device.printed().len(), 1);
    manager.shutdown().await.unwrap();
}
