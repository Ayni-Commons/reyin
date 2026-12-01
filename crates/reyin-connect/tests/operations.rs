//! Connector operations beyond job offers: cancel, status, probe, settings,
//! policy and CRL pushes, sync tickets, dispatch kinds and local rules.

#![allow(clippy::unwrap_used)]

mod common;

use ciborium::Value;
use common::{Fixture, NOW, local_policy, manager_with_printer, png, server_policy};
use reyin_connect::connector::{ConnectError, Connector, ConnectorConfig};
use reyin_connect::message::{
    CrlPush, JobCancel, PrinterQuery, PrinterSettings, RemoteSettings, SyncTicket,
};
use reyin_connect::offer::{JobKind, OfferError};
use reyin_connect::policy::{LocalPolicy, QuietHours};
use std::path::Path;

async fn open(dir: &Path, fixture: &Fixture, policy: LocalPolicy) -> Connector {
    Connector::open(
        ConnectorConfig {
            relay_url: url::Url::parse("ws://127.0.0.1:1").unwrap(),
            root_key: fixture.root.verifying_key(),
            state_dir: dir.join("state"),
            policy,
        },
        fixture.connector.clone(),
    )
    .await
    .unwrap()
}

fn media(width_um: i64, length_um: Option<i64>) -> Vec<(Value, Value)> {
    let mut entries = vec![(
        Value::Text("width_um".into()),
        Value::Integer(width_um.into()),
    )];
    if let Some(length) = length_um {
        entries.push((
            Value::Text("length_um".into()),
            Value::Integer(length.into()),
        ));
    }
    vec![(Value::Text("media".into()), Value::Map(entries))]
}

fn text_field<'a>(entries: &'a [(Value, Value)], key: &str) -> Option<&'a str> {
    entries
        .iter()
        .find(|(candidate, _)| matches!(candidate, Value::Text(text) if text == key))
        .and_then(|(_, value)| match value {
            Value::Text(text) => Some(text.as_str()),
            _ => None,
        })
}

fn policy_body(policy: &reyin_connect::policy::ServerPolicy) -> Value {
    Value::Map(vec![(Value::Text("policy".into()), policy.value())])
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn raster_offer_prints_and_reports_media_and_job_state() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new();
    let (manager, device, printer_uid) = manager_with_printer(dir.path()).await;
    let mut connector = open(dir.path(), &fixture, local_policy(&printer_uid)).await;
    let (welcome, signature) = fixture.welcome([1u8; 32], NOW, server_policy(&printer_uid));
    connector
        .apply_welcome(&welcome, &signature, &[1u8; 32], NOW)
        .await
        .unwrap();

    let inventory = connector.inventory(&manager).await;
    assert_eq!(inventory.len(), 1);
    assert_eq!(inventory[0].printer_uid, printer_uid);

    let body = fixture.offer_body(
        &png(),
        &printer_uid,
        "job-1",
        "raster",
        NOW + 300,
        media(60_000, Some(40_000)),
    );
    let envelope = fixture.envelope("job.offer", body, 1, NOW);
    let offer = connector.accept_offer(&envelope, NOW).await.unwrap();
    assert_eq!(offer.kind, JobKind::Raster);
    assert_eq!(offer.media.as_ref().unwrap().width_um, 60_000);
    let outcome = connector
        .execute_offer(&manager, &offer, NOW)
        .await
        .unwrap();
    assert_eq!(outcome.state, reyin::JobState::Completed);
    assert_eq!(device.printed().len(), 1);
    assert!(connector.jobs().get("job-1").is_some());

    // A second offer with the same job id is not printed again.
    let duplicate = fixture.offer_body(
        &png(),
        &printer_uid,
        "job-1",
        "raster",
        NOW + 300,
        Vec::new(),
    );
    let envelope = fixture.envelope("job.offer", duplicate, 2, NOW);
    let offer = connector.accept_offer(&envelope, NOW).await.unwrap();
    assert_eq!(
        connector.execute_offer(&manager, &offer, NOW).await,
        Err(ConnectError::Replay)
    );
    assert_eq!(device.printed().len(), 1);
    manager.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn printer_query_answers_with_status_and_probe_capabilities() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new();
    let (manager, _device, printer_uid) = manager_with_printer(dir.path()).await;
    let mut connector = open(dir.path(), &fixture, local_policy(&printer_uid)).await;
    let (welcome, signature) = fixture.welcome([1u8; 32], NOW, server_policy(&printer_uid));
    connector
        .apply_welcome(&welcome, &signature, &[1u8; 32], NOW)
        .await
        .unwrap();

    let query = PrinterQuery {
        request: "req-1".into(),
        printer_uid: printer_uid.clone(),
        probe: false,
    };
    let reply = connector.printer_status(&manager, &query).await;
    let entries = reply.as_map().unwrap();
    assert_eq!(text_field(entries, "request"), Some("req-1"));
    assert_eq!(
        text_field(entries, "printer_uid"),
        Some(printer_uid.as_str())
    );
    assert!(text_field(entries, "state").is_some());
    assert!(text_field(entries, "capabilities").is_none());

    let probe = PrinterQuery {
        probe: true,
        ..query
    };
    let reply = connector.printer_status(&manager, &probe).await;
    let entries = reply.as_map().unwrap();
    assert!(
        entries
            .iter()
            .any(|(key, _)| matches!(key, Value::Text(text) if text == "capabilities"))
    );

    let unknown = PrinterQuery {
        request: "req-2".into(),
        printer_uid: "not-exposed".into(),
        probe: false,
    };
    let reply = connector.printer_status(&manager, &unknown).await;
    let entries = reply.as_map().unwrap();
    assert_eq!(text_field(entries, "error"), Some("E_POLICY"));
    manager.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settings_require_the_local_remote_settings_permission() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new();
    let (manager, _device, printer_uid) = manager_with_printer(dir.path()).await;
    let mut policy = local_policy(&printer_uid);
    policy.allow_remote_settings = false;
    let mut connector = open(dir.path(), &fixture, policy).await;
    let (welcome, signature) = fixture.welcome([1u8; 32], NOW, server_policy(&printer_uid));
    connector
        .apply_welcome(&welcome, &signature, &[1u8; 32], NOW)
        .await
        .unwrap();
    let settings = PrinterSettings {
        request: "set-1".into(),
        printer_uid: printer_uid.clone(),
        settings: RemoteSettings {
            width_um: Some(50_000),
            darkness_pct: Some(20),
            ..RemoteSettings::default()
        },
    };
    let reply = connector.apply_settings(&manager, &settings, NOW).await;
    assert_eq!(
        text_field(reply.as_map().unwrap(), "error"),
        Some("E_POLICY"),
        "a disabled local permission is not lifted by the server policy"
    );

    // The state directory is exclusively locked while a connector is open.
    drop(connector);
    let mut policy = local_policy(&printer_uid);
    policy.allow_remote_settings = true;
    let mut connector = open(dir.path(), &fixture, policy).await;
    let (welcome, signature) = fixture.welcome_with(
        [1u8; 32],
        NOW,
        server_policy(&printer_uid),
        0,
        2,
        NOW + 5,
        NOW + 3_600,
        &[],
    );
    connector
        .apply_welcome(&welcome, &signature, &[1u8; 32], NOW)
        .await
        .unwrap();
    let reply = connector.apply_settings(&manager, &settings, NOW).await;
    let entries = reply.as_map().unwrap();
    assert_eq!(text_field(entries, "request"), Some("set-1"));
    assert!(text_field(entries, "error").is_none());
    manager.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_and_raw_dispatch_apply_the_raw_filter() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new();
    let (manager, device, printer_uid) = manager_with_printer(dir.path()).await;
    let mut policy = local_policy(&printer_uid);
    policy.allow_native = true;
    policy.allow_raw = true;
    let mut connector = open(dir.path(), &fixture, policy).await;
    let (welcome, signature) = fixture.welcome([1u8; 32], NOW, server_policy(&printer_uid));
    connector
        .apply_welcome(&welcome, &signature, &[1u8; 32], NOW)
        .await
        .unwrap();

    let zpl = b"^XA^FO20,20^A0N,30,30^FDrelay^FS^XZ";
    let language = vec![(Value::Text("language".into()), Value::Text("zpl".into()))];
    let body = fixture.offer_body(
        zpl,
        &printer_uid,
        "job-native",
        "native",
        NOW + 300,
        language.clone(),
    );
    let envelope = fixture.envelope("job.offer", body, 1, NOW);
    let offer = connector.accept_offer(&envelope, NOW).await.unwrap();
    let outcome = connector
        .execute_offer(&manager, &offer, NOW)
        .await
        .unwrap();
    assert_eq!(outcome.state, reyin::JobState::Completed);
    assert_eq!(device.printed().len(), 1);

    let filtered = fixture.offer_body(
        b"~HS",
        &printer_uid,
        "job-raw-bad",
        "raw",
        NOW + 300,
        language.clone(),
    );
    let envelope = fixture.envelope("job.offer", filtered, 2, NOW);
    let offer = connector.accept_offer(&envelope, NOW).await.unwrap();
    assert!(matches!(
        connector.execute_offer(&manager, &offer, NOW).await,
        Err(ConnectError::Offer(OfferError::Policy(_)))
    ));
    assert_eq!(
        device.printed().len(),
        1,
        "a filtered payload is not printed"
    );

    let raw = fixture.offer_body(
        b"^XA^FO10,10^FDraw^FS^XZ",
        &printer_uid,
        "job-raw",
        "raw",
        NOW + 300,
        language,
    );
    let envelope = fixture.envelope("job.offer", raw, 3, NOW);
    let offer = connector.accept_offer(&envelope, NOW).await.unwrap();
    let outcome = connector
        .execute_offer(&manager, &offer, NOW)
        .await
        .unwrap();
    assert_eq!(outcome.state, reyin::JobState::Completed);
    assert_eq!(device.printed().len(), 2);
    manager.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn e2e_jobs_need_a_trusted_sender_and_are_not_replayed() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new();
    let (manager, device, printer_uid) = manager_with_printer(dir.path()).await;
    let mut connector = open(dir.path(), &fixture, local_policy(&printer_uid)).await;
    let (welcome, signature) = fixture.welcome([1u8; 32], NOW, server_policy(&printer_uid));
    connector
        .apply_welcome(&welcome, &signature, &[1u8; 32], NOW)
        .await
        .unwrap();

    let client = ed25519_dalek::SigningKey::from_bytes(&[21u8; 32]);
    let sender_key_id = reyin_connect::cert::key_id(&client.verifying_key().to_bytes());
    let job = reyin_connect::payload::seal_e2e(
        &client,
        &fixture.connector.x25519_public(),
        &fixture.connector_id,
        &printer_uid,
        "e2e-1",
        &png(),
        NOW + 300,
    )
    .unwrap();
    let body = Value::Map(vec![
        (
            Value::Text("printer_uid".into()),
            Value::Text(printer_uid.clone()),
        ),
        (Value::Text("kind".into()), Value::Text("e2e".into())),
        (Value::Text("job_id".into()), Value::Text("e2e-1".into())),
        (
            Value::Text("expires_at".into()),
            Value::Integer((NOW + 300).into()),
        ),
        (
            Value::Text("sender_key_id".into()),
            Value::Text(sender_key_id.clone()),
        ),
        (Value::Text("e2e".into()), job.value()),
    ]);
    let envelope = fixture.envelope("job.offer", body, 1, NOW);
    let offer = connector.accept_offer(&envelope, NOW).await.unwrap();
    assert_eq!(offer.kind, JobKind::E2e);
    assert_eq!(
        connector.execute_offer(&manager, &offer, NOW).await,
        Err(ConnectError::Policy("unknown end-to-end sender".into()))
    );
    connector.trust_e2e_sender(sender_key_id, client.verifying_key());
    let outcome = connector
        .execute_offer(&manager, &offer, NOW)
        .await
        .unwrap();
    assert_eq!(outcome.state, reyin::JobState::Completed);
    assert_eq!(device.printed().len(), 1);
    assert!(matches!(
        connector.execute_offer(&manager, &offer, NOW).await,
        Err(ConnectError::Replay)
    ));
    manager.shutdown().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_job_cancels_the_tracked_local_job() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new();
    let (manager, _device, printer_uid) = manager_with_printer(dir.path()).await;
    let mut connector = open(dir.path(), &fixture, local_policy(&printer_uid)).await;
    let (welcome, signature) = fixture.welcome([1u8; 32], NOW, server_policy(&printer_uid));
    connector
        .apply_welcome(&welcome, &signature, &[1u8; 32], NOW)
        .await
        .unwrap();
    let body = fixture.offer_body(
        &png(),
        &printer_uid,
        "job-cancel",
        "raster",
        NOW + 300,
        Vec::new(),
    );
    let envelope = fixture.envelope("job.offer", body, 1, NOW);
    let offer = connector.accept_offer(&envelope, NOW).await.unwrap();
    connector
        .execute_offer(&manager, &offer, NOW)
        .await
        .unwrap();

    connector
        .cancel_job(
            &manager,
            &JobCancel {
                job_id: "job-cancel".into(),
            },
            NOW,
        )
        .await
        .unwrap();
    assert!(
        connector
            .jobs()
            .get("job-cancel")
            .unwrap()
            .state
            .is_terminal()
    );
    assert_eq!(
        connector
            .cancel_job(
                &manager,
                &JobCancel {
                    job_id: "missing".into()
                },
                NOW,
            )
            .await,
        Err(ConnectError::Policy("unknown job".into()))
    );
    manager.shutdown().await.unwrap();
}

#[tokio::test]
async fn policy_ticket_and_crl_pushes_update_the_session() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new();
    let mut connector = open(dir.path(), &fixture, local_policy("printer")).await;
    let (welcome, signature) = fixture.welcome([1u8; 32], NOW, server_policy("printer"));
    connector
        .apply_welcome(&welcome, &signature, &[1u8; 32], NOW)
        .await
        .unwrap();

    let pushed = reyin_connect::policy::ServerPolicy {
        exposed: vec!["printer".into()],
        allow_raw: false,
        allow_native: false,
        allow_remote_settings: false,
        max_payload_mib: 4,
        require_confirm_reprint: true,
    };
    connector.apply_policy_push(pushed.clone()).unwrap();
    let effective = connector.effective_policy().unwrap();
    assert_eq!(effective.max_payload_mib, 4);
    assert!(effective.require_confirm_reprint);

    let (crl, crl_signature) = fixture.signed_crl(2, NOW + 5, NOW + 3_600, &[]);
    connector
        .apply_crl_push(
            &CrlPush {
                crl,
                signature: crl_signature,
            },
            NOW + 10,
        )
        .await
        .unwrap();
    assert_eq!(connector.state().time_floor, NOW + 5);

    let ticket = SyncTicket {
        hub: "https://sync.example/v1".into(),
        ticket: "header.payload.signature".into(),
        expires_at: NOW + 600,
    };
    connector.apply_sync_ticket(ticket.clone());
    assert_eq!(connector.take_sync_ticket(), Some(ticket));
    assert!(connector.sync_ticket().is_none());
}

#[tokio::test]
async fn quiet_hours_and_reprint_confirmation_run_before_decryption() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new();
    let mut policy = local_policy("printer");
    policy.quiet_hours = Some(QuietHours { start: 0, end: 12 });
    let mut connector = open(dir.path(), &fixture, policy).await;
    let mut server = server_policy("printer");
    server.require_confirm_reprint = true;
    let (welcome, signature) = fixture.welcome([1u8; 32], NOW, server);
    connector
        .apply_welcome(&welcome, &signature, &[1u8; 32], NOW)
        .await
        .unwrap();
    let reprint = vec![(Value::Text("reprint".into()), Value::Bool(true))];
    let body = fixture.offer_body(
        &png(),
        "printer",
        "job-quiet",
        "raster",
        NOW + 300,
        reprint.clone(),
    );
    let envelope = fixture.envelope("job.offer", body, 1, NOW);
    let offer = connector.accept_offer(&envelope, NOW).await.unwrap();
    assert!(matches!(
        connector.check_offer(&offer, NOW),
        Err(ConnectError::Offer(OfferError::Policy(_)))
    ));

    // 12:00 UTC ends the quiet window; the reprint still needs a confirmation.
    let no_quiet = NOW + 12 * 3600;
    let body = fixture.offer_body(
        &png(),
        "printer",
        "job-quiet-2",
        "raster",
        no_quiet + 300,
        reprint,
    );
    let envelope = fixture.envelope("job.offer", body, 2, no_quiet);
    let offer = connector.accept_offer(&envelope, no_quiet).await.unwrap();
    assert!(
        matches!(
            connector.check_offer(&offer, no_quiet),
            Err(ConnectError::Policy(_) | ConnectError::Offer(OfferError::Policy(_)))
        ),
        "a reprint without a confirmer is rejected"
    );
    connector.set_confirmer(std::sync::Arc::new(|_| true));
    connector.check_offer(&offer, no_quiet).unwrap();
}

#[tokio::test]
async fn a_wall_clock_rollback_cannot_reset_freshness_checks() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new();
    let mut connector = open(dir.path(), &fixture, local_policy("printer")).await;
    let (welcome, signature) = fixture.welcome([1u8; 32], NOW, server_policy("printer"));
    connector
        .apply_welcome(&welcome, &signature, &[1u8; 32], NOW)
        .await
        .unwrap();
    // Observe a wall clock one day in the past: the guarded time stays at NOW.
    let envelope = fixture.envelope("policy", policy_body(&server_policy("printer")), 1, NOW);
    connector
        .accept_control(&envelope, NOW - 86_400)
        .await
        .unwrap();
    assert!(
        connector.state().clock_high_water >= NOW,
        "the high-water mark never moves backwards"
    );

    // A reloaded connector keeps the high-water mark, so a message that would be
    // expired for the rolled-back wall clock is still judged against the real time.
    drop(connector);
    let mut reloaded = open(dir.path(), &fixture, local_policy("printer")).await;
    assert!(reloaded.state().clock_high_water >= NOW);
    let (fresh, fresh_signature) = fixture.welcome_with(
        [1u8; 32],
        NOW,
        server_policy("printer"),
        1,
        2,
        NOW,
        NOW + 3_600,
        &[],
    );
    reloaded
        .apply_welcome(&fresh, &fresh_signature, &[1u8; 32], NOW)
        .await
        .unwrap();
    let envelope = fixture.envelope("policy", policy_body(&server_policy("printer")), 2, NOW);
    reloaded
        .accept_control(&envelope, NOW - 86_400)
        .await
        .unwrap();
}
