//! Rejection matrix for the connector protocol.
//!
//! Covers wrong connector/account, replayed and expired messages, revoked or
//! uncertified keys, stale and rolled-back revocation lists, non-canonical or
//! duplicated CBOR, payload tampering, low-order keys and policy violations.

#![allow(clippy::unwrap_used)]

mod common;

use ciborium::Value;
use common::{Fixture, NOW, local_policy, server_policy};
use ed25519_dalek::{Signer, SigningKey};
use reyin_connect::cert::key_id;
use reyin_connect::connector::{ConnectError, Connector, ConnectorConfig};
use reyin_connect::message::CrlPush;
use reyin_connect::offer::{JobOffer, OfferError};
use reyin_connect::payload::{PayloadError, seal_e2e, seal_payload};
use reyin_connect::session::SessionError;
use reyin_connect::state::ConnectorState;
use reyin_connect::wire::{decode_frame, message_frame};
use std::path::Path;

async fn connected(dir: &Path, fixture: &Fixture) -> Connector {
    let mut connector = Connector::open(
        ConnectorConfig {
            relay_url: url::Url::parse("ws://127.0.0.1:1").unwrap(),
            root_key: fixture.root.verifying_key(),
            state_dir: dir.join("state"),
            policy: local_policy("printer"),
        },
        fixture.connector.clone(),
    )
    .await
    .unwrap();
    let (welcome, signature) = fixture.welcome([1u8; 32], NOW, server_policy("printer"));
    connector
        .apply_welcome(&welcome, &signature, &[1u8; 32], NOW)
        .await
        .unwrap();
    connector
}

fn policy_body(policy: &reyin_connect::policy::ServerPolicy) -> Value {
    Value::Map(vec![(Value::Text("policy".into()), policy.value())])
}

#[tokio::test]
async fn welcome_and_envelope_rejections() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new();
    let mut connector = connected(dir.path(), &fixture).await;

    // Wrong connector nonce.
    let (welcome, signature) = fixture.welcome([1u8; 32], NOW, server_policy("printer"));
    assert_eq!(
        connector
            .apply_welcome(&welcome, &signature, &[2u8; 32], NOW)
            .await,
        Err(ConnectError::Session(SessionError::Identity)),
        "welcome must be bound to the connector nonce"
    );

    // Tampered welcome signature.
    let mut tampered = signature;
    tampered[0] ^= 1;
    assert!(matches!(
        connector
            .apply_welcome(&welcome, &tampered, &[1u8; 32], NOW)
            .await,
        Err(ConnectError::Session(SessionError::Signature))
    ));

    // Wrong connector id inside the signed welcome.
    let mut wrong_connector = welcome.clone();
    wrong_connector.connector_id = "another-connector".into();
    let wrong_signature = wrong_connector.sign(&fixture.signing).unwrap();
    assert_eq!(
        connector
            .apply_welcome(&wrong_connector, &wrong_signature, &[1u8; 32], NOW)
            .await,
        Err(ConnectError::Session(SessionError::Identity))
    );

    // Root key other than the pinned one.
    let mut other = Connector::open(
        ConnectorConfig {
            relay_url: url::Url::parse("ws://127.0.0.1:1").unwrap(),
            root_key: SigningKey::from_bytes(&[99u8; 32]).verifying_key(),
            state_dir: dir.path().join("other-state"),
            policy: local_policy("printer"),
        },
        fixture.connector.clone(),
    )
    .await
    .unwrap();
    assert!(matches!(
        other
            .apply_welcome(&welcome, &signature, &[1u8; 32], NOW)
            .await,
        Err(ConnectError::Session(
            SessionError::Cert(_) | SessionError::Signature
        ))
    ));

    // Revoked signing certificate: the connector holds the key id as revoked.
    let mut revoked = ConnectorState::default();
    revoked
        .revoked_key_ids
        .insert(key_id(&fixture.signing.verifying_key().to_bytes()));
    revoked
        .save(&dir.path().join("revoked-state"))
        .await
        .unwrap();
    let mut connector = Connector::open(
        ConnectorConfig {
            relay_url: url::Url::parse("ws://127.0.0.1:1").unwrap(),
            root_key: fixture.root.verifying_key(),
            state_dir: dir.path().join("revoked-state"),
            policy: local_policy("printer"),
        },
        fixture.connector.clone(),
    )
    .await
    .unwrap();
    assert!(matches!(
        connector
            .apply_welcome(&welcome, &signature, &[1u8; 32], NOW)
            .await,
        Err(ConnectError::Session(SessionError::Signature))
    ));

    // Envelope rejections against a fresh session.
    let mut connector = connected(&dir.path().join("envelopes"), &fixture).await;
    let body = policy_body(&server_policy("printer"));
    let envelope = fixture.envelope("policy", body.clone(), 1, NOW);
    let mut wrong_account = envelope.clone();
    wrong_account.account = "another-account".into();
    wrong_account.signature = wrong_account.signature(&fixture.signing).unwrap();
    assert_eq!(
        connector.accept_control(&wrong_account, NOW).await,
        Err(ConnectError::Session(SessionError::Identity))
    );
    let mut wrong_connector = envelope.clone();
    wrong_connector.connector_id = "another-connector".into();
    wrong_connector.signature = wrong_connector.signature(&fixture.signing).unwrap();
    assert_eq!(
        connector.accept_control(&wrong_connector, NOW).await,
        Err(ConnectError::Session(SessionError::Identity))
    );
    let mut expired = envelope.clone();
    expired.exp = NOW - 1;
    expired.signature = expired.signature(&fixture.signing).unwrap();
    assert_eq!(
        connector.accept_control(&expired, NOW).await,
        Err(ConnectError::Session(SessionError::Expired))
    );
    let mut far_future = envelope.clone();
    far_future.exp = NOW + 3_600;
    far_future.signature = far_future.signature(&fixture.signing).unwrap();
    assert_eq!(
        connector.accept_control(&far_future, NOW).await,
        Err(ConnectError::Session(SessionError::Expired)),
        "an expiry beyond five minutes is rejected"
    );
    let mut unknown_key = envelope.clone();
    unknown_key.key_id = "sha256:not-certified".into();
    unknown_key.signature = unknown_key.signature(&fixture.signing).unwrap();
    assert_eq!(
        connector.accept_control(&unknown_key, NOW).await,
        Err(ConnectError::Session(SessionError::Signature))
    );
    let mut bad_signature = envelope.clone();
    bad_signature.signature[1] ^= 1;
    assert_eq!(
        connector.accept_control(&bad_signature, NOW).await,
        Err(ConnectError::Session(SessionError::Signature))
    );
    let envelope = fixture.envelope("policy", body, 2, NOW);
    connector.accept_control(&envelope, NOW).await.unwrap();
    assert_eq!(
        connector.accept_control(&envelope, NOW).await,
        Err(ConnectError::Replay),
        "a replayed envelope is rejected"
    );
}

#[tokio::test]
async fn frame_decoder_rejections() {
    use ciborium::Value;

    let raw_map = |entries: Vec<(Value, Value)>| {
        let mut bytes = Vec::new();
        ciborium::ser::into_writer(&Value::Map(entries), &mut bytes).unwrap();
        bytes
    };
    // Unsorted keys are not canonical.
    let unsorted = raw_map(vec![
        (Value::Text("envelope".into()), Value::Text("x".into())),
        (Value::Text("t".into()), Value::Text("ping".into())),
    ]);
    assert_eq!(
        decode_frame(&unsorted),
        Err(reyin_connect::wire::WireError::Malformed)
    );
    // Duplicate keys.
    let duplicate = raw_map(vec![
        (Value::Text("t".into()), Value::Text("ping".into())),
        (Value::Text("t".into()), Value::Text("pong".into())),
    ]);
    assert_eq!(
        decode_frame(&duplicate),
        Err(reyin_connect::wire::WireError::Malformed)
    );
    // Trailing bytes.
    let mut frame = reyin_connect::codec::encode(&Value::Map(vec![(
        Value::Text("t".into()),
        Value::Text("ping".into()),
    )]))
    .unwrap();
    frame.push(0);
    assert_eq!(
        decode_frame(&frame),
        Err(reyin_connect::wire::WireError::Malformed)
    );
    // A frame type that disagrees with the signed envelope kind.
    let fixture = Fixture::new();
    let envelope = fixture.envelope("policy", Value::Null, 1, NOW);
    let mut frame = message_frame(&envelope);
    if let Value::Map(entries) = &mut frame {
        for (key, value) in entries.iter_mut() {
            if matches!(key, Value::Text(text) if text == "t") {
                *value = Value::Text("job.offer".into());
            }
        }
    }
    assert_eq!(
        reyin_connect::wire::parse_message(&frame),
        Err(reyin_connect::wire::WireError::Malformed)
    );
}

#[tokio::test]
async fn crl_push_rejections() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new();
    let mut connector = connected(dir.path(), &fixture).await;
    let signing_key_id = key_id(&fixture.signing.verifying_key().to_bytes());

    // Untrusted signer.
    let (crl, _) = fixture.signed_crl(2, NOW + 5, NOW + 3_600, &[]);
    let untrusted = SigningKey::from_bytes(&[77u8; 32]);
    let mut push = CrlPush {
        crl,
        signature: untrusted
            .sign(
                &reyin_connect::codec::canonical(
                    "reyin connect crl v1",
                    reyin_connect::cert::RevocationList {
                        seq: 2,
                        reset_epoch: 0,
                        revoked_key_ids: Vec::new(),
                        issued_at: NOW + 5,
                        next_update: NOW + 3_600,
                    }
                    .value(),
                )
                .unwrap(),
            )
            .to_bytes(),
    };
    assert_eq!(
        connector.apply_crl_push(&push, NOW + 10).await,
        Err(ConnectError::Session(SessionError::Signature))
    );

    // Stale list.
    let (stale, stale_signature) = fixture.signed_crl(2, NOW - 900_000, NOW - 800_000, &[]);
    push.crl = stale;
    push.signature = stale_signature;
    assert_eq!(
        connector.apply_crl_push(&push, NOW + 10).await,
        Err(ConnectError::Session(SessionError::StaleStatus))
    );

    // Future-dated list.
    let (future, future_signature) = fixture.signed_crl(2, NOW + 10_000, NOW + 20_000, &[]);
    push.crl = future;
    push.signature = future_signature;
    assert_eq!(
        connector.apply_crl_push(&push, NOW + 10).await,
        Err(ConnectError::Session(SessionError::StaleStatus))
    );

    // A reconnect resend of the current list is idempotent; the same sequence
    // with different content is a rollback and is rejected.
    let (fresh, fresh_signature) = fixture.signed_crl(2, NOW + 5, NOW + 3_600, &[]);
    push.crl = fresh.clone();
    push.signature = fresh_signature;
    connector.apply_crl_push(&push, NOW + 10).await.unwrap();
    connector
        .apply_crl_push(&push, NOW + 20)
        .await
        .expect("an identical list is accepted again on reconnect");
    let (mut reissued, _) = fixture.signed_crl(2, NOW + 6, NOW + 3_600, &[]);
    reissued.issued_at = NOW + 6;
    let mut reissued_push = push.clone();
    reissued_push.crl = reissued.clone();
    reissued_push.signature = fixture
        .status
        .sign(&reyin_connect::codec::canonical("reyin connect crl v1", reissued.value()).unwrap())
        .to_bytes();
    assert!(matches!(
        connector.apply_crl_push(&reissued_push, NOW + 30).await,
        Err(ConnectError::Session(SessionError::State(_)))
    ));

    // A reset epoch newer than any root-signed reset is rejected.
    let (mut reset_epoch, _) = fixture.signed_crl(3, NOW + 6, NOW + 3_600, &[]);
    reset_epoch.reset_epoch = 7;
    push.crl = reset_epoch.clone();
    push.signature = fixture
        .status
        .sign(
            &reyin_connect::codec::canonical("reyin connect crl v1", reset_epoch.value()).unwrap(),
        )
        .to_bytes();
    assert!(matches!(
        connector.apply_crl_push(&push, NOW + 30).await,
        Err(ConnectError::Session(SessionError::State(_)))
    ));

    // Revoking a key id the connector never saw certified is rejected.
    let (mut unknown, _) = fixture.signed_crl(4, NOW + 7, NOW + 3_600, &["sha256:never-certified"]);
    unknown.revoked_key_ids = vec!["sha256:never-certified".into()];
    push.crl = unknown;
    push.signature = fixture
        .status
        .sign(&reyin_connect::codec::canonical("reyin connect crl v1", push.crl.value()).unwrap())
        .to_bytes();
    assert!(matches!(
        connector.apply_crl_push(&push, NOW + 40).await,
        Err(ConnectError::Session(SessionError::State(_)))
    ));
    assert!(!connector.state().is_revoked(&signing_key_id));
}

#[tokio::test]
async fn payload_and_policy_rejections() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new();
    let connector = connected(dir.path(), &fixture).await;
    let key = &fixture.connector;

    let (ephemeral, sealed_key, sealed_payload, sha) = seal_payload(
        &key.x25519_public(),
        &fixture.connector_id,
        &[9u8; 16],
        b"png",
    )
    .unwrap();
    let body =
        |ephemeral: [u8; 32], sealed_key: Vec<u8>, sealed_payload: Vec<u8>, sha: [u8; 32]| {
            Value::Map(vec![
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
                    Value::Integer((NOW + 300).into()),
                ),
            ])
        };

    let offer = JobOffer::parse(&body(
        ephemeral,
        sealed_key.clone(),
        sealed_payload.clone(),
        sha,
    ))
    .unwrap();
    assert_eq!(
        offer.decrypt(key, "another-connector"),
        Err(OfferError::Payload(PayloadError::Decrypt))
    );
    assert_eq!(offer.decrypt(key, &fixture.connector_id).unwrap(), b"png");

    // Tampered ciphertext.
    let mut tampered = sealed_payload.clone();
    tampered[24] ^= 1;
    let offer = JobOffer::parse(&body(ephemeral, sealed_key.clone(), tampered, sha)).unwrap();
    assert!(matches!(
        offer.decrypt(key, &fixture.connector_id),
        Err(OfferError::Payload(PayloadError::Decrypt))
    ));

    // Hash mismatch after correct decryption.
    let mut wrong_hash = sha;
    wrong_hash[0] ^= 1;
    let offer = JobOffer::parse(&body(
        ephemeral,
        sealed_key.clone(),
        sealed_payload.clone(),
        wrong_hash,
    ))
    .unwrap();
    assert!(matches!(
        offer.decrypt(key, &fixture.connector_id),
        Err(OfferError::Payload(PayloadError::Hash))
    ));

    // Low-order ephemeral key: the all-zero shared secret is rejected.
    let offer = JobOffer::parse(&body([0u8; 32], sealed_key, sealed_payload, sha)).unwrap();
    assert_eq!(
        offer.decrypt(key, &fixture.connector_id),
        Err(OfferError::Payload(PayloadError::KeyExchange))
    );

    // Policy rejections before decryption.
    let (ephemeral, sealed_key, sealed_payload, sha) = seal_payload(
        &key.x25519_public(),
        &fixture.connector_id,
        &[9u8; 16],
        b"png",
    )
    .unwrap();
    let offer = JobOffer::parse(&body(ephemeral, sealed_key, sealed_payload, sha)).unwrap();
    let mut policy = connector.effective_policy().unwrap();
    policy.exposed.clear();
    assert!(matches!(
        offer.check_policy(&policy, NOW),
        Err(OfferError::Policy(_))
    ));
    let mut policy = connector.effective_policy().unwrap();
    policy.max_payload_mib = 0;
    assert!(matches!(
        offer.check_policy(&policy, NOW),
        Err(OfferError::Policy(_))
    ));

    // Raw and native need their local permissions.
    let raw = Value::Map(vec![
        (
            Value::Text("printer_uid".into()),
            Value::Text("printer".into()),
        ),
        (Value::Text("kind".into()), Value::Text("raw".into())),
        (Value::Text("job_id".into()), Value::Text("job-raw".into())),
        (Value::Text("language".into()), Value::Text("zpl".into())),
        (Value::Text("dispatch".into()), Value::Bytes(vec![9u8; 16])),
        (Value::Text("ephemeral".into()), Value::Bytes(vec![1u8; 32])),
        (Value::Text("sealed_key".into()), Value::Bytes(Vec::new())),
        (
            Value::Text("sealed_payload".into()),
            Value::Bytes(Vec::new()),
        ),
        (
            Value::Text("payload_sha256".into()),
            Value::Bytes(vec![0u8; 32]),
        ),
        (
            Value::Text("expires_at".into()),
            Value::Integer((NOW + 300).into()),
        ),
    ]);
    let raw = JobOffer::parse(&raw).unwrap();
    let policy = connector.effective_policy().unwrap();
    assert!(!policy.allow_raw);
    assert!(matches!(
        raw.check_policy(&policy, NOW),
        Err(OfferError::Policy(_))
    ));
}

#[tokio::test]
async fn e2e_rejections() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new();
    let mut connector = connected(dir.path(), &fixture).await;
    let client = SigningKey::from_bytes(&[21u8; 32]);
    let sender_key_id = key_id(&client.verifying_key().to_bytes());
    let job = seal_e2e(
        &client,
        &fixture.connector.x25519_public(),
        &fixture.connector_id,
        "printer",
        "e2e-1",
        b"png",
        NOW + 300,
    )
    .unwrap();

    let body = |job: reyin_connect::payload::E2eJob| {
        Value::Map(vec![
            (
                Value::Text("printer_uid".into()),
                Value::Text("printer".into()),
            ),
            (Value::Text("kind".into()), Value::Text("e2e".into())),
            (
                Value::Text("job_id".into()),
                Value::Text(job.job_id.clone()),
            ),
            (
                Value::Text("expires_at".into()),
                Value::Integer(job.expires_at.into()),
            ),
            (
                Value::Text("sender_key_id".into()),
                Value::Text(sender_key_id.clone()),
            ),
            (Value::Text("e2e".into()), job.value()),
        ])
    };

    // Wrong connector id is rejected by the signature check.
    let offer = JobOffer::parse(&body(job.clone())).unwrap();
    assert!(matches!(
        offer.open_e2e(
            &fixture.connector,
            "other-connector",
            &client.verifying_key(),
            NOW
        ),
        Err(OfferError::Payload(PayloadError::Signature))
    ));
    // Expired and too far ahead.
    assert!(matches!(
        offer.open_e2e(
            &fixture.connector,
            &fixture.connector_id,
            &client.verifying_key(),
            NOW + 400
        ),
        Err(OfferError::Payload(PayloadError::Expired))
    ));
    assert!(matches!(
        offer.open_e2e(
            &fixture.connector,
            &fixture.connector_id,
            &client.verifying_key(),
            NOW - 90_000
        ),
        Err(OfferError::Payload(PayloadError::Expired))
    ));
    // Tampered signature.
    let mut tampered = job.clone();
    tampered.signature[0] ^= 1;
    let offer = JobOffer::parse(&body(tampered)).unwrap();
    assert!(matches!(
        offer.open_e2e(
            &fixture.connector,
            &fixture.connector_id,
            &client.verifying_key(),
            NOW
        ),
        Err(OfferError::Payload(PayloadError::Signature))
    ));
    // A bit flip in the ciphertext changes the signed digest.
    let mut tampered = job.clone();
    tampered.ciphertext[0] ^= 1;
    let offer = JobOffer::parse(&body(tampered)).unwrap();
    assert!(matches!(
        offer.open_e2e(
            &connector_keys(&fixture),
            &fixture.connector_id,
            &client.verifying_key(),
            NOW
        ),
        Err(OfferError::Payload(PayloadError::Signature))
    ));
    let _ = connector.take_sync_ticket();
}

fn connector_keys(fixture: &Fixture) -> reyin_connect::keys::DeviceKeys {
    fixture.connector.clone()
}
