//! Regression tests for the connector.
//!
//! Every test here fails on the reviewed head unless the finding is fixed; the
//! test is kept as the regression for the fix.

#![allow(clippy::unwrap_used)]

mod common;

use ciborium::Value;
use common::{Fixture, NOW, local_policy, server_policy};
use ed25519_dalek::{Signer, SigningKey};
use reyin_connect::cert::{CertRole, Certificate, RecoveryReset, RevocationList, key_id};
use reyin_connect::codec::canonical;
use reyin_connect::connector::{ConnectError, Connector, ConnectorConfig};
use reyin_connect::message::CrlPush;
use reyin_connect::offer::{JobKind, JobOffer, OfferError};
use reyin_connect::payload::{PayloadError, seal_payload};
use reyin_connect::session::{Envelope, SessionError, SignedCertificate, Welcome};
use reyin_connect::state::{ConnectorState, MAX_SEQUENCE_STEP, StateError};
use reyin_model::driver::Driver;
use std::path::Path;

async fn open(dir: &Path, fixture: &Fixture) -> Connector {
    Connector::open(
        ConnectorConfig {
            relay_url: url::Url::parse("ws://127.0.0.1:1").unwrap(),
            root_key: fixture.root.verifying_key(),
            state_dir: dir.join("state"),
            policy: local_policy("printer"),
        },
        fixture.connector.clone(),
    )
    .await
    .unwrap()
}

fn custom_cert(
    fixture: &Fixture,
    signer: &SigningKey,
    role: CertRole,
    not_before: i64,
    not_after: i64,
) -> SignedCertificate {
    let cert = Certificate {
        key_id: key_id(&signer.verifying_key().to_bytes()),
        role,
        pubkey: signer.verifying_key().to_bytes(),
        not_before,
        not_after,
    };
    let signature = fixture
        .root
        .sign(&canonical("reyin connect cert v1", cert.value()).unwrap())
        .to_bytes();
    SignedCertificate { cert, signature }
}

fn sign_reset(fixture: &Fixture, reset: &RecoveryReset) -> [u8; 64] {
    fixture
        .root
        .sign(&canonical("reyin connect reset v1", reset.value()).unwrap())
        .to_bytes()
}

fn signed_crl_custom(
    signer: &SigningKey,
    seq: u64,
    reset_epoch: u64,
    issued_at: i64,
    next_update: i64,
    revoked: &[&str],
) -> (RevocationList, [u8; 64]) {
    let crl = RevocationList {
        seq,
        reset_epoch,
        revoked_key_ids: revoked.iter().map(|id| (*id).to_string()).collect(),
        issued_at,
        next_update,
    };
    let signature = signer
        .sign(&canonical("reyin connect crl v1", crl.value()).unwrap())
        .to_bytes();
    (crl, signature)
}

fn policy_body(policy: &reyin_connect::policy::ServerPolicy) -> Value {
    Value::Map(vec![(Value::Text("policy".into()), policy.value())])
}

#[allow(clippy::too_many_arguments)]
fn signed_welcome(
    fixture: &Fixture,
    nonce_c: [u8; 32],
    now: i64,
    certs: Vec<SignedCertificate>,
    crl: RevocationList,
    crl_signature: [u8; 64],
    newest_reset: Option<(RecoveryReset, [u8; 64])>,
    seq_base: u64,
    signer: &SigningKey,
    policy: reyin_connect::policy::ServerPolicy,
) -> (Welcome, [u8; 64]) {
    let welcome = Welcome {
        signer_key_id: key_id(&signer.verifying_key().to_bytes()),
        nonce_c,
        connector_id: fixture.connector_id.clone(),
        account: fixture.account.clone(),
        session: "session".into(),
        heartbeat_s: 30,
        certs,
        crl,
        crl_signature,
        newest_reset,
        policy,
        seq_base,
        issued_at: now,
    };
    let signature = welcome.sign(signer).unwrap();
    (welcome, signature)
}

#[tokio::test]
async fn c1_a_root_signed_reset_actually_applies() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new();
    let mut connector = open(dir.path(), &fixture).await;
    let signing_cert = fixture.signed_cert(&fixture.signing, CertRole::Signing, NOW);
    let status_cert = fixture.signed_cert(&fixture.status, CertRole::Status, NOW);
    // The reset must leave the welcome's own signer trusted (SE-4 M2).
    let revoked = "sha256:old-signing".to_string();
    let (crl, crl_signature) = fixture.signed_crl(6, NOW - 100, NOW + 3_600, &[]);
    let reset = RecoveryReset {
        epoch: 3,
        issued_at: NOW,
        connector_id: None,
        floor: NOW - 100,
        revoked_key_ids: vec![revoked],
        highest_seq: vec![("sha256:old-status".into(), 5)],
    };
    let reset_signature = sign_reset(&fixture, &reset);
    let (welcome, signature) = signed_welcome(
        &fixture,
        [1u8; 32],
        NOW,
        vec![signing_cert, status_cert],
        crl,
        crl_signature,
        Some((reset, reset_signature)),
        0,
        &fixture.signing,
        server_policy("printer"),
    );
    connector
        .apply_welcome(&welcome, &signature, &[1u8; 32], NOW)
        .await
        .unwrap();
    let state = connector.state();
    assert_eq!(state.reset_epoch, 3, "reset epoch is applied");
    assert_eq!(state.time_floor, NOW - 100, "reset floor is applied");
    assert!(
        state
            .revoked_key_ids
            .iter()
            .any(|id| id.starts_with("sha256:")),
        "reset revocation set is applied"
    );
    assert_eq!(
        state.status_sequence.get("sha256:old-status"),
        Some(&5),
        "reset status sequences are applied"
    );
    assert!(
        state
            .status_sequence
            .contains_key(&key_id(&fixture.status.verifying_key().to_bytes())),
        "the welcome CRL is applied after the reset"
    );
}

#[tokio::test]
async fn c2_a_reconnect_with_the_same_crl_is_accepted_and_a_rollback_is_not() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new();
    let mut first = open(dir.path(), &fixture).await;
    let (welcome, signature) = fixture.welcome([1u8; 32], NOW, server_policy("printer"));
    first
        .apply_welcome(&welcome, &signature, &[1u8; 32], NOW)
        .await
        .unwrap();
    drop(first);

    // Reconnect 60 s later: the relay sends the same current list (same seq and
    // content) with a fresh nonce-bound welcome.
    let mut second = open(dir.path(), &fixture).await;
    let (reconnect, reconnect_signature) = fixture.welcome_with(
        [2u8; 32],
        NOW + 60,
        server_policy("printer"),
        0,
        1,
        NOW,
        NOW + 3_600,
        &[],
    );
    second
        .apply_welcome(&reconnect, &reconnect_signature, &[2u8; 32], NOW + 60)
        .await
        .expect("the current list must be accepted again on reconnect");
    drop(second);

    // A same-seq list with different content is a rollback/equivocation.
    let mut third = open(dir.path(), &fixture).await;
    let (rollback, rollback_signature) = fixture.welcome_with(
        [3u8; 32],
        NOW + 120,
        server_policy("printer"),
        0,
        1,
        NOW + 1,
        NOW + 3_600,
        &[],
    );
    assert!(
        matches!(
            third
                .apply_welcome(&rollback, &rollback_signature, &[3u8; 32], NOW + 120)
                .await,
            Err(ConnectError::Session(
                SessionError::StaleStatus | SessionError::State(_)
            ))
        ),
        "a same-seq list with different content is rejected"
    );
}

#[tokio::test]
async fn c3_a_reset_and_its_crl_in_the_same_welcome_are_accepted() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new();
    let mut connector = open(dir.path(), &fixture).await;
    let signing_cert = fixture.signed_cert(&fixture.signing, CertRole::Signing, NOW);
    let status_cert = fixture.signed_cert(&fixture.status, CertRole::Status, NOW);
    let status_key_id = status_cert.cert.key_id.clone();
    let reset = RecoveryReset {
        epoch: 2,
        issued_at: NOW,
        connector_id: None,
        floor: NOW - 50,
        revoked_key_ids: Vec::new(),
        highest_seq: vec![(status_key_id.clone(), 4)],
    };
    let reset_signature = sign_reset(&fixture, &reset);
    let (crl, crl_signature) =
        signed_crl_custom(&fixture.status, 5, reset.epoch, NOW - 50, NOW + 3_600, &[]);
    let (welcome, signature) = signed_welcome(
        &fixture,
        [1u8; 32],
        NOW,
        vec![signing_cert, status_cert],
        crl,
        crl_signature,
        Some((reset, reset_signature)),
        0,
        &fixture.signing,
        server_policy("printer"),
    );
    connector
        .apply_welcome(&welcome, &signature, &[1u8; 32], NOW)
        .await
        .expect("a list carrying the reset epoch must be accepted with the reset");
    assert_eq!(connector.state().reset_epoch, 2);
    assert_eq!(
        connector.state().status_sequence.get(&status_key_id),
        Some(&5)
    );
}

#[tokio::test]
async fn f1_a_welcome_crl_revokes_the_signing_key_for_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new();
    let mut connector = open(dir.path(), &fixture).await;
    let signing_cert = fixture.signed_cert(&fixture.signing, CertRole::Signing, NOW);
    let status_cert = fixture.signed_cert(&fixture.status, CertRole::Status, NOW);
    let signing_key_id = signing_cert.cert.key_id.clone();
    // The welcome list revokes the key that signed the welcome itself.
    let (crl, crl_signature) = signed_crl_custom(
        &fixture.status,
        1,
        0,
        NOW,
        NOW + 3_600,
        &[signing_key_id.as_str()],
    );
    let (welcome, signature) = signed_welcome(
        &fixture,
        [1u8; 32],
        NOW,
        vec![signing_cert, status_cert],
        crl,
        crl_signature,
        None,
        0,
        &fixture.signing,
        server_policy("printer"),
    );
    connector
        .apply_welcome(&welcome, &signature, &[1u8; 32], NOW)
        .await
        .expect("the welcome was valid when it was signed");
    assert!(connector.state().is_revoked(&signing_key_id));
    let mut message = Envelope {
        connector_id: fixture.connector_id.clone(),
        account: fixture.account.clone(),
        kind: "policy".into(),
        key_id: signing_key_id,
        seq: 1,
        exp: NOW + 60,
        body: policy_body(&server_policy("printer")),
        signature: [0u8; 64],
    };
    message.signature = message.signature(&fixture.signing).unwrap();
    assert_eq!(
        connector.accept_control(&message, NOW).await,
        Err(ConnectError::Session(SessionError::Signature)),
        "a key revoked by the welcome CRL must stop being trusted for the session"
    );
}

#[tokio::test]
async fn f1_b_a_pushed_list_signed_by_a_revoked_status_key_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new();
    let mut connector = open(dir.path(), &fixture).await;
    let status_b = SigningKey::from_bytes(&[71u8; 32]);
    let signing_cert = fixture.signed_cert(&fixture.signing, CertRole::Signing, NOW);
    let status_cert = fixture.signed_cert(&fixture.status, CertRole::Status, NOW);
    let status_b_cert = custom_cert(
        &fixture,
        &status_b,
        CertRole::Status,
        NOW - 10,
        NOW + 100_000,
    );
    let revoked_status_id = status_cert.cert.key_id.clone();
    // The welcome list, signed by the independent status key, revokes the
    // connector's other status key.
    let (crl, crl_signature) = signed_crl_custom(
        &status_b,
        1,
        0,
        NOW,
        NOW + 3_600,
        &[revoked_status_id.as_str()],
    );
    let (welcome, signature) = signed_welcome(
        &fixture,
        [1u8; 32],
        NOW,
        vec![signing_cert, status_cert, status_b_cert],
        crl,
        crl_signature,
        None,
        0,
        &fixture.signing,
        server_policy("printer"),
    );
    connector
        .apply_welcome(&welcome, &signature, &[1u8; 32], NOW)
        .await
        .unwrap();
    assert!(connector.state().is_revoked(&revoked_status_id));
    let (push_crl, push_signature) =
        signed_crl_custom(&fixture.status, 3, 0, NOW + 10, NOW + 3_600, &[]);
    let push = CrlPush {
        crl: push_crl,
        signature: push_signature,
    };
    assert_eq!(
        connector.apply_crl_push(&push, NOW + 10).await,
        Err(ConnectError::Session(SessionError::Signature)),
        "a status key revoked by the welcome list cannot sign a pushed list"
    );
}

#[tokio::test]
async fn h1_e2e_outer_fields_must_match_the_client_signed_inner_job() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new();
    let connector = open(dir.path(), &fixture).await;
    let client = SigningKey::from_bytes(&[21u8; 32]);
    let job = reyin_connect::payload::seal_e2e(
        &client,
        &fixture.connector.x25519_public(),
        &fixture.connector_id,
        "printer-a",
        "e2e-1",
        b"png",
        NOW + 300,
    )
    .unwrap();
    let body = |job_id: &str, printer: &str, expires_at: i64| {
        Value::Map(vec![
            (
                Value::Text("printer_uid".into()),
                Value::Text(printer.to_string()),
            ),
            (Value::Text("kind".into()), Value::Text("e2e".into())),
            (
                Value::Text("job_id".into()),
                Value::Text(job_id.to_string()),
            ),
            (
                Value::Text("expires_at".into()),
                Value::Integer(expires_at.into()),
            ),
            (
                Value::Text("sender_key_id".into()),
                Value::Text(key_id(&client.verifying_key().to_bytes())),
            ),
            (Value::Text("e2e".into()), job.value()),
        ])
    };
    // Redirect: the outer printer differs from the signed target.
    assert!(
        matches!(
            JobOffer::parse(&body("e2e-1", "printer-b", NOW + 300)),
            Err(OfferError::Malformed)
        ),
        "an outer printer that differs from the signed job is rejected"
    );
    // Redirect: the outer job id differs from the signed job id.
    assert!(
        matches!(
            JobOffer::parse(&body("other-job", "printer-a", NOW + 300)),
            Err(OfferError::Malformed)
        ),
        "an outer job id that differs from the signed job is rejected"
    );
    // Redirect: the outer expiry differs from the signed expiry.
    assert!(
        matches!(
            JobOffer::parse(&body("e2e-1", "printer-a", NOW + 600)),
            Err(OfferError::Malformed)
        ),
        "an outer expiry that differs from the signed job is rejected"
    );
    let offer = JobOffer::parse(&body("e2e-1", "printer-a", NOW + 300)).unwrap();
    assert_eq!(offer.kind, JobKind::E2e);
    let policy = local_policy("printer-a").effective(&server_policy("printer-a"));
    offer.check_policy(&policy, NOW).unwrap();
    let _ = &connector;
}

#[tokio::test]
async fn h2_expired_certificates_stop_being_accepted_after_the_welcome() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new();
    let mut connector = open(dir.path(), &fixture).await;
    let signing = SigningKey::from_bytes(&[41u8; 32]);
    let status = SigningKey::from_bytes(&[42u8; 32]);
    let not_after = NOW + 10_000;
    let crl = RevocationList {
        seq: 1,
        reset_epoch: 0,
        revoked_key_ids: Vec::new(),
        issued_at: NOW,
        next_update: NOW + 3_600,
    };
    let crl_signature = status
        .sign(&canonical("reyin connect crl v1", crl.value()).unwrap())
        .to_bytes();
    let (welcome, signature) = signed_welcome(
        &fixture,
        [1u8; 32],
        NOW,
        vec![
            custom_cert(&fixture, &signing, CertRole::Signing, NOW - 10, not_after),
            custom_cert(&fixture, &status, CertRole::Status, NOW - 10, not_after),
        ],
        crl,
        crl_signature,
        None,
        0,
        &signing,
        server_policy("printer"),
    );
    connector
        .apply_welcome(&welcome, &signature, &[1u8; 32], NOW)
        .await
        .unwrap();
    let policy_body = Value::Map(vec![(
        Value::Text("policy".into()),
        server_policy("printer").value(),
    )]);
    let late = not_after + 10;
    let mut message = Envelope {
        connector_id: fixture.connector_id.clone(),
        account: fixture.account.clone(),
        kind: "policy".into(),
        key_id: key_id(&signing.verifying_key().to_bytes()),
        seq: 1,
        exp: late + 60,
        body: policy_body,
        signature: [0u8; 64],
    };
    message.signature = message.signature(&signing).unwrap();
    assert_eq!(
        connector.accept_control(&message, late).await,
        Err(ConnectError::Session(SessionError::Signature)),
        "a signing certificate outside its window is no longer accepted"
    );

    // The same applies to pushed revocation lists signed by an expired status key.
    let mut push = CrlPush {
        crl: RevocationList {
            seq: 2,
            reset_epoch: 0,
            revoked_key_ids: Vec::new(),
            issued_at: NOW + 9_000,
            next_update: NOW + 20_000,
        },
        signature: [0u8; 64],
    };
    push.signature = status
        .sign(&canonical("reyin connect crl v1", push.crl.value()).unwrap())
        .to_bytes();
    assert_eq!(
        connector.apply_crl_push(&push, late).await,
        Err(ConnectError::Session(SessionError::Signature)),
        "an expired status key cannot sign a new list"
    );
}

#[tokio::test]
async fn h3_a_reset_for_another_connector_is_not_applied() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new();
    let other = RecoveryReset {
        epoch: 3,
        issued_at: NOW,
        connector_id: Some("another-connector".into()),
        floor: NOW + 5_000,
        revoked_key_ids: vec!["sha256:other".into()],
        highest_seq: vec![("sha256:other-status".into(), 9)],
    };
    let mut connector = open(dir.path(), &fixture).await;
    let signing_cert = fixture.signed_cert(&fixture.signing, CertRole::Signing, NOW);
    let status_cert = fixture.signed_cert(&fixture.status, CertRole::Status, NOW);
    let (crl, crl_signature) = fixture.signed_crl(1, NOW, NOW + 3_600, &[]);
    let (welcome, signature) = signed_welcome(
        &fixture,
        [1u8; 32],
        NOW,
        vec![signing_cert, status_cert],
        crl,
        crl_signature,
        Some((other.clone(), sign_reset(&fixture, &other))),
        0,
        &fixture.signing,
        server_policy("printer"),
    );
    connector
        .apply_welcome(&welcome, &signature, &[1u8; 32], NOW)
        .await
        .unwrap();
    assert_eq!(
        connector.state().reset_epoch,
        0,
        "foreign reset is not applied"
    );
    assert_eq!(
        connector.state().time_floor,
        NOW,
        "foreign reset floor is ignored"
    );
    assert!(
        !connector
            .state()
            .revoked_key_ids
            .iter()
            .any(|id| id == "sha256:other"),
        "foreign reset revocations are ignored"
    );
    assert_eq!(connector.state().seen_reset_epoch, 3);

    // A wildcard reset applies to every connector.
    let wildcard = RecoveryReset {
        connector_id: None,
        ..other
    };
    let mut connector = open(&dir.path().join("wildcard"), &fixture).await;
    let signing_cert = fixture.signed_cert(&fixture.signing, CertRole::Signing, NOW);
    let status_cert = fixture.signed_cert(&fixture.status, CertRole::Status, NOW);
    let later = NOW + 6_000;
    let (crl, crl_signature) = fixture.signed_crl(6, NOW + 5_000, NOW + 9_000, &[]);
    let (welcome, signature) = signed_welcome(
        &fixture,
        [1u8; 32],
        later,
        vec![signing_cert, status_cert],
        crl,
        crl_signature,
        Some((wildcard.clone(), sign_reset(&fixture, &wildcard))),
        0,
        &fixture.signing,
        server_policy("printer"),
    );
    connector
        .apply_welcome(&welcome, &signature, &[1u8; 32], later)
        .await
        .unwrap();
    assert_eq!(connector.state().reset_epoch, 3, "wildcard reset applies");
}

#[tokio::test]
async fn m1_sequence_is_a_per_connector_floor_across_key_rotation() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new();
    let mut connector = open(dir.path(), &fixture).await;
    let first_key = SigningKey::from_bytes(&[51u8; 32]);
    let second_key = SigningKey::from_bytes(&[52u8; 32]);
    let status_cert = fixture.signed_cert(&fixture.status, CertRole::Status, NOW);
    let (crl, crl_signature) = fixture.signed_crl(1, NOW, NOW + 3_600, &[]);
    let first_certs = vec![
        custom_cert(
            &fixture,
            &first_key,
            CertRole::Signing,
            NOW - 10,
            NOW + 100_000,
        ),
        status_cert.clone(),
    ];
    let (welcome, signature) = signed_welcome(
        &fixture,
        [1u8; 32],
        NOW,
        first_certs,
        crl.clone(),
        crl_signature,
        None,
        0,
        &first_key,
        server_policy("printer"),
    );
    connector
        .apply_welcome(&welcome, &signature, &[1u8; 32], NOW)
        .await
        .unwrap();
    let policy_body = Value::Map(vec![(
        Value::Text("policy".into()),
        server_policy("printer").value(),
    )]);
    let mut message = Envelope {
        connector_id: fixture.connector_id.clone(),
        account: fixture.account.clone(),
        kind: "policy".into(),
        key_id: key_id(&first_key.verifying_key().to_bytes()),
        seq: 5,
        exp: NOW + 60,
        body: policy_body.clone(),
        signature: [0u8; 64],
    };
    message.signature = message.signature(&first_key).unwrap();
    connector.accept_control(&message, NOW).await.unwrap();
    assert_eq!(connector.state().sequence_floor, 5);

    // Rotation: the relay introduces a new signing key and reports seq_base.
    let (crl2, crl2_signature) = fixture.signed_crl(2, NOW + 60, NOW + 3_600, &[]);
    let (welcome2, signature2) = signed_welcome(
        &fixture,
        [2u8; 32],
        NOW + 60,
        vec![
            custom_cert(
                &fixture,
                &first_key,
                CertRole::Signing,
                NOW - 10,
                NOW + 100_000,
            ),
            custom_cert(
                &fixture,
                &second_key,
                CertRole::Signing,
                NOW - 10,
                NOW + 100_000,
            ),
            status_cert,
        ],
        crl2,
        crl2_signature,
        None,
        5,
        &second_key,
        server_policy("printer"),
    );
    connector
        .apply_welcome(&welcome2, &signature2, &[2u8; 32], NOW + 60)
        .await
        .unwrap();
    let mut low = Envelope {
        connector_id: fixture.connector_id.clone(),
        account: fixture.account.clone(),
        kind: "policy".into(),
        key_id: key_id(&second_key.verifying_key().to_bytes()),
        seq: 5,
        exp: NOW + 120,
        body: policy_body.clone(),
        signature: [0u8; 64],
    };
    low.signature = low.signature(&second_key).unwrap();
    assert_eq!(
        connector.accept_control(&low, NOW + 60).await,
        Err(ConnectError::Replay),
        "a low sequence from a rotated key is rejected by the connector floor"
    );
    let mut next = low.clone();
    next.seq = 6;
    next.signature = next.signature(&second_key).unwrap();
    connector.accept_control(&next, NOW + 60).await.unwrap();

    // A welcome that lowers seq_base below the persisted floor is a replay.
    let (crl3, crl3_signature) = fixture.signed_crl(3, NOW + 120, NOW + 3_600, &[]);
    let (lower, lower_signature) = signed_welcome(
        &fixture,
        [3u8; 32],
        NOW + 120,
        vec![
            custom_cert(
                &fixture,
                &first_key,
                CertRole::Signing,
                NOW - 10,
                NOW + 100_000,
            ),
            custom_cert(
                &fixture,
                &second_key,
                CertRole::Signing,
                NOW - 10,
                NOW + 100_000,
            ),
            fixture.signed_cert(&fixture.status, CertRole::Status, NOW),
        ],
        crl3,
        crl3_signature,
        None,
        4,
        &second_key,
        server_policy("printer"),
    );
    assert_eq!(
        connector
            .apply_welcome(&lower, &lower_signature, &[3u8; 32], NOW + 120)
            .await,
        Err(ConnectError::Session(SessionError::Replay)),
        "a lower seq_base closes the session"
    );
}

fn policy_message(fixture: &Fixture, signer: &SigningKey, seq: u64, exp: i64) -> Envelope {
    let mut message = Envelope {
        connector_id: fixture.connector_id.clone(),
        account: fixture.account.clone(),
        kind: "policy".into(),
        key_id: key_id(&signer.verifying_key().to_bytes()),
        seq,
        exp,
        body: policy_body(&server_policy("printer")),
        signature: [0u8; 64],
    };
    message.signature = message.signature(signer).unwrap();
    message
}

/// SE-4 M2: a stolen signing key raises the floor; the root-signed reset that
/// revokes it lowers the floor again, so the relay's next key is accepted.
#[tokio::test]
async fn se4_m2_a_recovery_reset_lowers_a_floor_raised_by_a_stolen_key() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new();
    let mut connector = open(dir.path(), &fixture).await;
    let stolen = &fixture.signing;
    let stolen_id = key_id(&stolen.verifying_key().to_bytes());
    let fresh = SigningKey::from_bytes(&[62u8; 32]);
    let status_cert = fixture.signed_cert(&fixture.status, CertRole::Status, NOW);
    let status_key_id = status_cert.cert.key_id.clone();
    let stolen_cert = fixture.signed_cert(stolen, CertRole::Signing, NOW);
    let fresh_cert = custom_cert(&fixture, &fresh, CertRole::Signing, NOW - 10, NOW + 100_000);
    let (crl, crl_signature) = fixture.signed_crl(1, NOW, NOW + 3_600, &[]);
    let (welcome, signature) = signed_welcome(
        &fixture,
        [1u8; 32],
        NOW,
        vec![stolen_cert.clone(), status_cert.clone()],
        crl,
        crl_signature,
        None,
        3,
        stolen,
        server_policy("printer"),
    );
    connector
        .apply_welcome(&welcome, &signature, &[1u8; 32], NOW)
        .await
        .unwrap();

    // The thief signs as far as the bound allows, twice: the floor is now far
    // above anything the honest relay will allocate.
    let jump = 3 + MAX_SEQUENCE_STEP;
    for seq in [jump, jump + MAX_SEQUENCE_STEP] {
        let message = policy_message(&fixture, stolen, seq, NOW + 60);
        connector.accept_control(&message, NOW).await.unwrap();
    }
    let honest = |nonce: u8, crl_seq: u64, reset: Option<(RecoveryReset, [u8; 64])>| {
        let epoch = reset.as_ref().map_or(0, |(reset, _)| reset.epoch);
        let revoked = if epoch == 0 {
            vec![]
        } else {
            vec![stolen_id.as_str()]
        };
        let (crl, crl_signature) =
            signed_crl_custom(&fixture.status, crl_seq, epoch, NOW, NOW + 3_600, &revoked);
        signed_welcome(
            &fixture,
            [nonce; 32],
            NOW + 60,
            vec![stolen_cert.clone(), fresh_cert.clone(), status_cert.clone()],
            crl,
            crl_signature,
            reset,
            7,
            &fresh,
            server_policy("printer"),
        )
    };
    let (blocked, blocked_signature) = honest(2, 2, None);
    assert_eq!(
        connector
            .apply_welcome(&blocked, &blocked_signature, &[2u8; 32], NOW + 60)
            .await,
        Err(ConnectError::Session(SessionError::Replay)),
        "without a reset the honest relay is locked out"
    );

    let reset = RecoveryReset {
        epoch: 1,
        issued_at: NOW + 60,
        connector_id: Some(fixture.connector_id.clone()),
        floor: NOW,
        revoked_key_ids: vec![stolen_id.clone()],
        highest_seq: vec![(status_key_id, 2)],
    };
    let reset_signature = sign_reset(&fixture, &reset);
    let (recovered, recovered_signature) = honest(3, 3, Some((reset, reset_signature)));
    connector
        .apply_welcome(&recovered, &recovered_signature, &[3u8; 32], NOW + 60)
        .await
        .expect("the reset revoking the stolen key lowers the floor");
    assert_eq!(connector.state().last_sequence(), 7);
    let message = policy_message(&fixture, &fresh, 8, NOW + 120);
    connector.accept_control(&message, NOW + 60).await.unwrap();
    assert_eq!(connector.state().last_sequence(), 8);
}

/// SE-4 M2 review: the honest relay adopted a floor the thief raised, the reset
/// revokes every recorded key and drops the floor to 0, and the relay's next
/// `seq_base` from a fresh key G is more than 2^32 above it: the welcome that
/// applied the reset must still be accepted.
#[tokio::test]
async fn se4_m2_the_welcome_applying_a_reset_is_not_bound_by_two_to_the_32() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new();
    let mut connector = open(dir.path(), &fixture).await;
    let stolen = &fixture.signing;
    let honest_f = SigningKey::from_bytes(&[63u8; 32]);
    let fresh_g = SigningKey::from_bytes(&[64u8; 32]);
    let id = |key: &SigningKey| key_id(&key.verifying_key().to_bytes());
    let status_cert = fixture.signed_cert(&fixture.status, CertRole::Status, NOW);
    let status_key_id = status_cert.cert.key_id.clone();
    let certs = vec![
        fixture.signed_cert(stolen, CertRole::Signing, NOW),
        custom_cert(
            &fixture,
            &honest_f,
            CertRole::Signing,
            NOW - 10,
            NOW + 100_000,
        ),
        custom_cert(
            &fixture,
            &fresh_g,
            CertRole::Signing,
            NOW - 10,
            NOW + 100_000,
        ),
        status_cert,
    ];
    let welcome_from = |nonce: u8, crl_seq: u64, seq_base: u64, signer: &SigningKey| {
        let (crl, crl_signature) = fixture.signed_crl(crl_seq, NOW, NOW + 3_600, &[]);
        signed_welcome(
            &fixture,
            [nonce; 32],
            NOW,
            certs.clone(),
            crl,
            crl_signature,
            None,
            seq_base,
            signer,
            server_policy("printer"),
        )
    };
    let (w1, s1) = welcome_from(1, 1, 3, stolen);
    connector
        .apply_welcome(&w1, &s1, &[1u8; 32], NOW)
        .await
        .unwrap();
    let just_under = 3 + MAX_SEQUENCE_STEP - 1;
    let message = policy_message(&fixture, stolen, just_under, NOW + 60);
    connector.accept_control(&message, NOW).await.unwrap();
    // The honest relay adopts the reported last_seq and allocates above it.
    let relay_counter = just_under + 1;
    let (w2, s2) = welcome_from(2, 2, relay_counter, &honest_f);
    connector
        .apply_welcome(&w2, &s2, &[2u8; 32], NOW)
        .await
        .unwrap();
    let message = policy_message(
        &fixture,
        stolen,
        relay_counter + MAX_SEQUENCE_STEP,
        NOW + 60,
    );
    connector.accept_control(&message, NOW).await.unwrap();

    let reset = RecoveryReset {
        epoch: 1,
        issued_at: NOW,
        connector_id: Some(fixture.connector_id.clone()),
        floor: NOW,
        revoked_key_ids: vec![id(stolen), id(&honest_f)],
        highest_seq: vec![(status_key_id, 2)],
    };
    let reset_signature = sign_reset(&fixture, &reset);
    let revoked = [id(stolen), id(&honest_f)];
    let revoked: Vec<&str> = revoked.iter().map(String::as_str).collect();
    let (crl, crl_signature) = signed_crl_custom(&fixture.status, 3, 1, NOW, NOW + 3_600, &revoked);
    let (w3, s3) = signed_welcome(
        &fixture,
        [3u8; 32],
        NOW,
        certs.clone(),
        crl,
        crl_signature,
        Some((reset, reset_signature)),
        relay_counter + 1,
        &fresh_g,
        server_policy("printer"),
    );
    connector
        .apply_welcome(&w3, &s3, &[3u8; 32], NOW)
        .await
        .expect("the welcome applying the reset accepts the relay's seq_base");
    assert_eq!(connector.state().last_sequence(), relay_counter + 1);
    let message = policy_message(&fixture, &fresh_g, relay_counter + 2, NOW + 60);
    connector.accept_control(&message, NOW).await.unwrap();
}

/// SE-4 M2 lead check: a thief carries the genuine reset that revokes its own
/// key inside a welcome it signs; the welcome is refused and nothing persists,
/// and the same reset then recovers through a welcome from a fresh key G.
#[tokio::test]
async fn se4_m2_a_welcome_signed_by_a_key_its_reset_revokes_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new();
    let mut connector = open(dir.path(), &fixture).await;
    let stolen = &fixture.signing;
    let stolen_id = key_id(&stolen.verifying_key().to_bytes());
    let fresh_g = SigningKey::from_bytes(&[65u8; 32]);
    let status_cert = fixture.signed_cert(&fixture.status, CertRole::Status, NOW);
    let status_key_id = status_cert.cert.key_id.clone();
    let certs = vec![
        fixture.signed_cert(stolen, CertRole::Signing, NOW),
        custom_cert(
            &fixture,
            &fresh_g,
            CertRole::Signing,
            NOW - 10,
            NOW + 100_000,
        ),
        status_cert,
    ];
    let (crl, crl_signature) = fixture.signed_crl(1, NOW, NOW + 3_600, &[]);
    let (w1, s1) = signed_welcome(
        &fixture,
        [1u8; 32],
        NOW,
        certs.clone(),
        crl,
        crl_signature,
        None,
        3,
        stolen,
        server_policy("printer"),
    );
    connector
        .apply_welcome(&w1, &s1, &[1u8; 32], NOW)
        .await
        .unwrap();

    let reset = RecoveryReset {
        epoch: 1,
        issued_at: NOW,
        connector_id: Some(fixture.connector_id.clone()),
        floor: NOW,
        revoked_key_ids: vec![stolen_id.clone()],
        highest_seq: vec![(status_key_id, 1)],
    };
    let reset_signature = sign_reset(&fixture, &reset);
    let (crl, crl_signature) = signed_crl_custom(
        &fixture.status,
        2,
        1,
        NOW,
        NOW + 3_600,
        &[stolen_id.as_str()],
    );
    let carrying = |nonce: u8, seq_base: u64, signer: &SigningKey| {
        signed_welcome(
            &fixture,
            [nonce; 32],
            NOW,
            certs.clone(),
            crl.clone(),
            crl_signature,
            Some((reset.clone(), reset_signature)),
            seq_base,
            signer,
            server_policy("printer"),
        )
    };
    let (hostile, hostile_signature) = carrying(2, u64::MAX, stolen);
    assert_eq!(
        connector
            .apply_welcome(&hostile, &hostile_signature, &[2u8; 32], NOW)
            .await,
        Err(ConnectError::Session(SessionError::Signature))
    );
    assert_eq!(
        connector.state().last_sequence(),
        3,
        "the floor does not move"
    );
    assert_eq!(
        connector.state().reset_epoch,
        0,
        "the reset is not consumed"
    );
    let reloaded = ConnectorState::load(&dir.path().join("state"))
        .await
        .unwrap();
    assert_eq!(reloaded.last_sequence(), 3);
    assert_eq!(reloaded.reset_epoch, 0);

    let (recovered, recovered_signature) = carrying(3, 10, &fresh_g);
    connector
        .apply_welcome(&recovered, &recovered_signature, &[3u8; 32], NOW)
        .await
        .expect("the same reset recovers through a trusted key");
    assert_eq!(connector.state().reset_epoch, 1);
    assert_eq!(connector.state().last_sequence(), 10);
}

/// SE-4 M2: a `seq_base` or `seq` more than 2^32 above the floor is refused
/// and the floor does not move.
#[tokio::test]
async fn se4_m2_a_sequence_jump_over_two_to_the_32_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new();
    let mut connector = open(dir.path(), &fixture).await;
    let certs = || {
        vec![
            fixture.signed_cert(&fixture.signing, CertRole::Signing, NOW),
            fixture.signed_cert(&fixture.status, CertRole::Status, NOW),
        ]
    };
    let (crl, crl_signature) = fixture.signed_crl(1, NOW, NOW + 3_600, &[]);
    let (poisoned, poisoned_signature) = signed_welcome(
        &fixture,
        [1u8; 32],
        NOW,
        certs(),
        crl.clone(),
        crl_signature,
        None,
        u64::MAX,
        &fixture.signing,
        server_policy("printer"),
    );
    assert_eq!(
        connector
            .apply_welcome(&poisoned, &poisoned_signature, &[1u8; 32], NOW)
            .await,
        Err(ConnectError::Session(SessionError::SequenceJump))
    );
    assert_eq!(connector.state().last_sequence(), 0);

    let (welcome, signature) = signed_welcome(
        &fixture,
        [2u8; 32],
        NOW,
        certs(),
        crl,
        crl_signature,
        None,
        5,
        &fixture.signing,
        server_policy("printer"),
    );
    connector
        .apply_welcome(&welcome, &signature, &[2u8; 32], NOW)
        .await
        .unwrap();
    for seq in [u64::MAX, 5 + MAX_SEQUENCE_STEP + 1] {
        let message = policy_message(&fixture, &fixture.signing, seq, NOW + 60);
        assert_eq!(
            connector.accept_control(&message, NOW).await,
            Err(ConnectError::Session(SessionError::SequenceJump))
        );
        assert_eq!(
            connector.state().last_sequence(),
            5,
            "the floor does not move"
        );
    }
    let edge = policy_message(&fixture, &fixture.signing, 5 + MAX_SEQUENCE_STEP, NOW + 60);
    connector.accept_control(&edge, NOW).await.unwrap();
}

#[tokio::test]
async fn m2_plaintext_relay_urls_are_rejected_except_for_loopback() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new();
    let remote = Connector::open(
        ConnectorConfig {
            relay_url: url::Url::parse("ws://relay.example/connect").unwrap(),
            root_key: fixture.root.verifying_key(),
            state_dir: dir.path().join("remote"),
            policy: local_policy("printer"),
        },
        fixture.connector.clone(),
    )
    .await;
    assert!(
        matches!(remote, Err(ConnectError::Policy(_))),
        "a plaintext remote relay URL is rejected"
    );
    let loopback = Connector::open(
        ConnectorConfig {
            relay_url: url::Url::parse("ws://127.0.0.1:1").unwrap(),
            root_key: fixture.root.verifying_key(),
            state_dir: dir.path().join("loopback"),
            policy: local_policy("printer"),
        },
        fixture.connector.clone(),
    )
    .await;
    assert!(
        loopback.is_ok(),
        "loopback plaintext is allowed for tests and local relays"
    );
}

#[test]
fn m3_raw_filter_matches_the_driver_rule_case_insensitively() {
    let fixture = Fixture::new();
    let keys = fixture.connector.clone();
    let dispatch = [9u8; 16];
    let (ephemeral, sealed_key, sealed_payload, sha) = seal_payload(
        &keys.x25519_public(),
        &fixture.connector_id,
        &dispatch,
        b"zpl",
    )
    .unwrap();
    let body = Value::Map(vec![
        (
            Value::Text("printer_uid".into()),
            Value::Text("printer".into()),
        ),
        (Value::Text("kind".into()), Value::Text("raw".into())),
        (Value::Text("job_id".into()), Value::Text("raw-1".into())),
        (Value::Text("language".into()), Value::Text("zpl".into())),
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
            Value::Integer((NOW + 300).into()),
        ),
    ]);
    let offer = JobOffer::parse(&body).unwrap();
    // The filter the engine hands over for the printer's real profile.
    let zpl = reyin_driver_zpl::ZplDriver.raw_filter(&reyin_model::testing::test_profile());
    offer
        .filter_raw_payload(zpl, b"^XA^FO10,10^FDok^FS^XZ")
        .expect("a complete raw ZPL document is allowed");
    for forbidden in [
        b"^XA^JU^XZ".as_slice(),
        b"^XA^ju^XZ".as_slice(),
        b"^XA^IDR:FILE^XZ".as_slice(),
        b"^XA^idR:FILE^XZ".as_slice(),
        b"^XA^JZ^XZ".as_slice(),
        b"^XA^jz^XZ".as_slice(),
        b"^XA^CC^XZ".as_slice(),
        b"^XA^cc^XZ".as_slice(),
        b"^XA^CT^XZ".as_slice(),
        b"^XA^ct^XZ".as_slice(),
        b"~HS".as_slice(),
        b"^XA^FDincomplete^".as_slice(),
        b"^XA^PQ5^XZ".as_slice(),
        b"^XA^DFE:X.ZPL^XZ".as_slice(),
        b"^XA^MD30^XZ".as_slice(),
        b"^XA^NPA^XZ".as_slice(),
    ] {
        assert!(
            matches!(
                offer.filter_raw_payload(zpl, forbidden),
                Err(OfferError::Policy(_))
            ),
            "raw payload {forbidden:?} is rejected"
        );
    }
}

#[test]
fn f2_an_identical_list_is_accepted_but_does_not_refresh_the_84_hour_budget() {
    let fixture = Fixture::new();
    let mut state = ConnectorState::default();
    state.known_key_ids.insert("sha256:status".into());
    let (crl, _) = fixture.signed_crl(1, NOW, NOW + 100 * 3600, &[]);
    state
        .apply_crl(&crl, "sha256:status", NOW, NOW)
        .expect("the first delivery is accepted");
    // An hour later the connector reconnects and the relay resends the same
    // current list: accepted idempotently, and the receipt time is unchanged.
    let one_hour = NOW + 3600;
    state
        .apply_crl(&crl, "sha256:status", one_hour, one_hour)
        .expect("the identical current list is accepted on reconnect");
    assert_eq!(
        state.crl_received_at, NOW,
        "an identical resend does not refresh the receipt time"
    );
    // Only at 85 h does the 84 h receipt rule reject it.
    let stale = NOW + 85 * 3600;
    match state.apply_crl(&crl, "sha256:status", stale, stale) {
        Err(StateError::Rule(reason)) => assert!(
            reason.contains("84 h"),
            "the rejection comes from the 84 h rule, got: {reason}"
        ),
        other => panic!("expected the 84 h receipt rule, got {other:?}"),
    }
}

#[test]
fn f3_a_list_with_a_reset_epoch_needs_the_reset_recorded_first() {
    let fixture = Fixture::new();
    let mut state = ConnectorState::default();
    state.known_key_ids.insert("sha256:status".into());
    let (crl, _) = signed_crl_custom(&fixture.status, 1, 2, NOW, NOW + 3_600, &[]);
    // If the reset is applied after the list (the old order), the list epoch is
    // unknown and the welcome fails.
    assert!(matches!(
        state.apply_crl(&crl, "sha256:status", NOW, NOW),
        Err(StateError::Rule(_))
    ));
    state.seen_reset_epoch = 2;
    state
        .apply_crl(&crl, "sha256:status", NOW, NOW)
        .expect("with the reset epoch recorded first the list is accepted");

    // The relay must still advance the status sequence above the reset value.
    let reset = RecoveryReset {
        epoch: 3,
        issued_at: NOW + 5,
        connector_id: None,
        floor: NOW,
        revoked_key_ids: Vec::new(),
        highest_seq: vec![("sha256:status".into(), 7)],
    };
    assert!(state.apply_reset(&reset));
    let (equal, _) = signed_crl_custom(&fixture.status, 7, 3, NOW + 10, NOW + 3_600, &[]);
    assert!(
        state
            .apply_crl(&equal, "sha256:status", NOW + 10, NOW + 10)
            .is_err(),
        "a list at the reset status sequence is not an advance"
    );
    let (above, _) = signed_crl_custom(&fixture.status, 8, 3, NOW + 10, NOW + 3_600, &[]);
    state
        .apply_crl(&above, "sha256:status", NOW + 10, NOW + 10)
        .expect("a list above the reset status sequence is accepted");
}

#[test]
fn f4_legacy_state_backfills_the_crl_fingerprint() {
    let fixture = Fixture::new();
    let mut state = ConnectorState::default();
    state.known_key_ids.insert("sha256:status".into());
    state.known_key_ids.insert("sha256:other".into());
    let (crl, _) = signed_crl_custom(
        &fixture.status,
        1,
        0,
        NOW,
        NOW + 100 * 3600,
        &["sha256:other"],
    );
    state.apply_crl(&crl, "sha256:status", NOW, NOW).unwrap();
    // Simulate a state file written before the fingerprint field existed.
    state.crl_fingerprint.clear();
    let reconnect = NOW + 3600;
    state
        .apply_crl(&crl, "sha256:status", reconnect, reconnect)
        .expect("the legacy identical list is accepted on reconnect");
    assert!(
        !state.crl_fingerprint.is_empty(),
        "the legacy match backfills the canonical fingerprint"
    );
    // A same-seq list with a different revoked set must now be rejected.
    let (changed, _) = signed_crl_custom(&fixture.status, 1, 0, NOW, NOW + 100 * 3600, &[]);
    let later = NOW + 2 * 3600;
    assert!(matches!(
        state.apply_crl(&changed, "sha256:status", later, later),
        Err(StateError::Rule(_))
    ));
}

#[test]
fn l1_crl_future_tolerance_is_exactly_600_seconds() {
    let fixture = Fixture::new();
    let mut state = ConnectorState::default();
    state.known_key_ids.insert("sha256:status".into());
    let (crl, _) = fixture.signed_crl(1, NOW + 600, NOW + 3_600, &[]);
    state
        .apply_crl(&crl, "sha256:status", NOW, NOW)
        .expect("the documented 600 s tolerance is accepted");
    let mut state = ConnectorState::default();
    state.known_key_ids.insert("sha256:status".into());
    let (future, _) = fixture.signed_crl(1, NOW + 601, NOW + 3_600, &[]);
    assert!(
        state.apply_crl(&future, "sha256:status", NOW, NOW).is_err(),
        "one second beyond the tolerance is rejected"
    );
}

#[tokio::test]
async fn l5_state_directory_is_exclusively_locked() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new();
    let first = open(dir.path(), &fixture).await;
    let second = Connector::open(
        ConnectorConfig {
            relay_url: url::Url::parse("ws://127.0.0.1:1").unwrap(),
            root_key: fixture.root.verifying_key(),
            state_dir: dir.path().join("state"),
            policy: local_policy("printer"),
        },
        fixture.connector.clone(),
    )
    .await;
    assert!(
        matches!(second, Err(ConnectError::State(_))),
        "two connectors cannot share one state directory"
    );
    drop(first);
    let third = Connector::open(
        ConnectorConfig {
            relay_url: url::Url::parse("ws://127.0.0.1:1").unwrap(),
            root_key: fixture.root.verifying_key(),
            state_dir: dir.path().join("state"),
            policy: local_policy("printer"),
        },
        fixture.connector.clone(),
    )
    .await;
    assert!(
        third.is_ok(),
        "the lock is released when the connector is dropped"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn l7_reprint_confirmation_runs_exactly_once() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new();
    let (manager, device, printer_uid) = common::manager_with_printer(dir.path()).await;
    let mut connector = Connector::open(
        ConnectorConfig {
            relay_url: url::Url::parse("ws://127.0.0.1:1").unwrap(),
            root_key: fixture.root.verifying_key(),
            state_dir: dir.path().join("state"),
            policy: local_policy(&printer_uid),
        },
        fixture.connector.clone(),
    )
    .await
    .unwrap();
    let mut server = server_policy(&printer_uid);
    server.require_confirm_reprint = true;
    let (welcome, signature) = fixture.welcome([1u8; 32], NOW, server);
    connector
        .apply_welcome(&welcome, &signature, &[1u8; 32], NOW)
        .await
        .unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    connector.set_confirmer(Arc::new(move |_| {
        counter.fetch_add(1, Ordering::SeqCst);
        true
    }));
    let body = fixture.offer_body(
        &common::png(),
        &printer_uid,
        "job-reprint",
        "raster",
        NOW + 300,
        vec![(Value::Text("reprint".into()), Value::Bool(true))],
    );
    let envelope = fixture.envelope("job.offer", body, 1, NOW);
    let offer = connector.accept_offer(&envelope, NOW).await.unwrap();
    // This is the session loop's accept path: check once, then execute prepared.
    connector.check_offer(&offer, NOW).unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1, "confirmation runs once");
    let outcome = connector
        .execute_prepared(&manager, &offer, NOW)
        .await
        .unwrap();
    assert_eq!(outcome.state, reyin::JobState::Completed);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "execution does not run the confirmer again"
    );
    assert!(!device.printed().is_empty());
    manager.shutdown().await.unwrap();
}

#[test]
fn l6_the_embedded_payload_ephemeral_must_equal_the_signed_field() {
    let fixture = Fixture::new();
    let keys = fixture.connector.clone();
    let dispatch = [9u8; 16];
    let (ephemeral, sealed_key, sealed_payload, sha) = seal_payload(
        &keys.x25519_public(),
        &fixture.connector_id,
        &dispatch,
        b"png",
    )
    .unwrap();
    let other = reyin_connect::keys::DeviceKeys::from_bytes([61u8; 32], [62u8; 32]);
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
            Value::Integer((NOW + 300).into()),
        ),
    ]);
    let offer = JobOffer::parse(&body).unwrap();
    assert_eq!(offer.decrypt(&keys, &fixture.connector_id).unwrap(), b"png");
    // Replace only the signed ephemeral field: the embedded 32-byte prefix in
    // sealed_key no longer matches, so the connector must refuse it explicitly.
    let mut entries = body.as_map().unwrap().clone();
    entries.retain(|(key, _)| !matches!(key, Value::Text(text) if text == "ephemeral"));
    entries.push((
        Value::Text("ephemeral".into()),
        Value::Bytes(other.x25519_public().to_vec()),
    ));
    let tampered = JobOffer::parse(&Value::Map(entries)).unwrap();
    assert_eq!(
        tampered.decrypt(&keys, &fixture.connector_id),
        Err(OfferError::Payload(PayloadError::KeyExchange))
    );
}

/// Fuzz F-1 (`connect_frame` timeout): a 237-byte frame of maps nested as map
/// keys made the canonical key sort re-encode subtrees inside its comparator, so
/// the decoder ran for over 10 s. It must now be decoded or refused at once.
#[test]
fn fz1_nested_map_keys_are_refused_quickly() {
    const FRAME: [u8; 237] = [
        0xd0, 0xa2, 0x60, 0xa2, 0x00, 0x60, 0xa2, 0x00, 0xa2, 0x00, 0x00, 0x00, 0x00, 0x2c, 0xa3,
        0x00, 0x00, 0x00, 0x2c, 0xa2, 0x60, 0xa2, 0x00, 0x00, 0x00, 0x2c, 0xa3, 0x00, 0x00, 0x00,
        0x2c, 0xa2, 0x60, 0xa2, 0x00, 0xa2, 0x00, 0x00, 0x2c, 0xa2, 0x00, 0x60, 0xa2, 0x00, 0x00,
        0x00, 0x2c, 0xa3, 0x00, 0x00, 0xa2, 0x00, 0x00, 0x00, 0x2c, 0xa3, 0x00, 0x2c, 0xa2, 0x60,
        0xa2, 0x00, 0x00, 0x00, 0x2c, 0xa3, 0x00, 0x00, 0x00, 0x2c, 0xa2, 0x60, 0xa2, 0x00, 0xa2,
        0x00, 0x00, 0x00, 0x2c, 0xa2, 0x60, 0xa2, 0x00, 0x00, 0x00, 0x2c, 0xa3, 0x00, 0x00, 0x00,
        0x2c, 0xa2, 0x60, 0xa2, 0x00, 0x00, 0x00, 0x2c, 0xa3, 0x00, 0x00, 0x00, 0x2c, 0xa2, 0x60,
        0xa2, 0x00, 0xa2, 0x00, 0x00, 0x00, 0x00, 0x2c, 0xa3, 0x00, 0x00, 0x00, 0x2c, 0xa2, 0x60,
        0xa2, 0x00, 0x00, 0x00, 0x2c, 0xa3, 0x00, 0x00, 0x00, 0x2c, 0xa2, 0x60, 0xa2, 0x00, 0x00,
        0x00, 0x2c, 0xa2, 0x60, 0xa2, 0x00, 0x00, 0x2c, 0xa2, 0x60, 0xa2, 0x00, 0x00, 0x00, 0x2c,
        0xa3, 0x00, 0x00, 0x00, 0x2c, 0xa2, 0x60, 0xa2, 0x00, 0xa2, 0x00, 0x00, 0x00, 0x00, 0x2c,
        0xa3, 0x00, 0x00, 0x00, 0x2c, 0xa2, 0x60, 0xa2, 0x00, 0x00, 0x00, 0x2c, 0xa3, 0x00, 0x00,
        0x00, 0x2c, 0xa2, 0x0f, 0x0f, 0x0f, 0x0f, 0x0f, 0x0f, 0x0f, 0x0f, 0x0f, 0x0f, 0x0f, 0x0f,
        0x0f, 0x0f, 0x0f, 0x0f, 0x0f, 0x0f, 0x0f, 0x0f, 0x0f, 0x0f, 0x0f, 0x0f, 0x0f, 0x0f, 0x0f,
        0x0f, 0x0f, 0x0f, 0x0f, 0x0f, 0x0f, 0x0f, 0x0f, 0x0f, 0x0f, 0x0f, 0x0f, 0x0f, 0x0f, 0x0f,
        0x0f, 0x00, 0x00, 0x2c, 0xa2, 0x60, 0xa2, 0x00, 0x00, 0x2c, 0xa2, 0x60,
    ];
    let started = std::time::Instant::now();
    let decoded = reyin_connect::wire::decode_frame(&FRAME);
    let elapsed = started.elapsed();
    assert!(decoded.is_err(), "the frame has no text `t` field");
    assert!(
        elapsed < std::time::Duration::from_secs(1),
        "took {elapsed:?}"
    );
}
