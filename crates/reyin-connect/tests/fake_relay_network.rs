//! Fake relay over a real WebSocket: full session, operations and a print
//! through the simulator. No live relay or TLS is used or claimed here.

#![allow(clippy::unwrap_used)]

mod common;

use std::time::Duration;

use ciborium::Value;
use common::{Fixture, NOW, local_policy, manager_with_printer, png, server_policy};
use futures_util::{SinkExt, StreamExt};
use reyin_connect::cert::key_id;
use reyin_connect::connector::{Connector, ConnectorConfig};
use reyin_connect::session::{Envelope, verify_auth};
use reyin_connect::wire::{
    decode_frame, encode_frame, hello_frame, parse_auth, ping_frame, welcome_frame,
};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;

async fn read_frame<S>(socket: &mut WebSocketStream<S>) -> (String, Value)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    loop {
        let message = socket
            .next()
            .await
            .expect("relay socket closed")
            .expect("relay frame");
        if let Message::Binary(bytes) = message {
            return decode_frame(&bytes).expect("canonical frame");
        }
    }
}

async fn send_frame<S>(socket: &mut WebSocketStream<S>, frame: Value)
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    socket
        .send(Message::Binary(encode_frame(frame).unwrap()))
        .await
        .unwrap();
}

fn body_field<'a>(body: &'a Value, key: &str) -> Option<&'a Value> {
    body.as_map()?
        .iter()
        .find(|(candidate, _)| matches!(candidate, Value::Text(text) if text == key))
        .map(|(_, value)| value)
}

fn text_field(body: &Value, key: &str) -> Option<String> {
    match body_field(body, key) {
        Some(Value::Text(text)) => Some(text.clone()),
        _ => None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn fake_relay_runs_operations_and_prints_through_the_simulator() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Fixture::new();
    let (manager, device, printer_uid) = manager_with_printer(dir.path()).await;
    let client = ed25519_dalek::SigningKey::from_bytes(&[21u8; 32]);
    let client_key_id = key_id(&client.verifying_key().to_bytes());

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server_fixture = Fixture::new();
    let server_printer = printer_uid.clone();
    let server_client = client.clone();
    let server_client_key_id = client_key_id.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();

        // 1. hello, then verify the signed auth frame.
        let nonce_s = [7u8; 32];
        send_frame(&mut socket, hello_frame(&nonce_s)).await;
        let (kind, auth, signature) = loop {
            let (kind, frame) = read_frame(&mut socket).await;
            if kind == "auth" {
                let (value, signature) = parse_auth(&frame).unwrap();
                break (kind, value, signature);
            }
        };
        assert_eq!(kind, "auth");
        let items = match &auth {
            Value::Array(items) => items.clone(),
            _ => panic!("auth value"),
        };
        let nonce_c: [u8; 32] = match &items[1] {
            Value::Bytes(bytes) => bytes.clone().try_into().unwrap(),
            _ => panic!("nonce_c"),
        };
        let ts = match &items[2] {
            Value::Integer(integer) => i64::try_from(*integer).unwrap(),
            _ => panic!("auth ts"),
        };
        verify_auth(
            &auth,
            &signature,
            &ed25519_dalek::VerifyingKey::from_bytes(&server_fixture.connector.ed25519_public())
                .unwrap(),
            &nonce_s,
            &nonce_c,
            &server_fixture.connector_id,
            0,
            ts,
            NOW,
        )
        .unwrap();

        // 2. welcome bound to the connector nonce.
        let (mut welcome, _) = server_fixture.welcome_with(
            nonce_c,
            NOW,
            server_policy(&server_printer),
            0,
            1,
            NOW,
            NOW + 3_600,
            &[],
        );
        welcome.nonce_c = nonce_c;
        let welcome_signature = welcome.sign(&server_fixture.signing).unwrap();
        let key = key_id(&server_fixture.signing.verifying_key().to_bytes());
        send_frame(
            &mut socket,
            welcome_frame(&key, &welcome, &welcome_signature),
        )
        .await;

        // 3. inventory and a sync-ticket request, answered with a ticket.
        let (kind, inventory) = read_frame(&mut socket).await;
        assert_eq!(kind, "inventory");
        let printers = match body_field(&inventory, "printers") {
            Some(Value::Array(printers)) => printers.clone(),
            _ => panic!("inventory printers"),
        };
        assert_eq!(printers.len(), 1);
        assert_eq!(
            text_field(&printers[0], "printer_uid").as_deref(),
            Some(server_printer.as_str())
        );
        let (kind, request) = read_frame(&mut socket).await;
        assert_eq!(kind, "sync.ticket_request");
        assert!(text_field(&request, "request").is_some());
        let ticket = Envelope {
            connector_id: server_fixture.connector_id.clone(),
            account: server_fixture.account.clone(),
            kind: "sync.ticket".into(),
            key_id: key.clone(),
            seq: 1,
            exp: NOW + 60,
            body: Value::Map(vec![
                (
                    Value::Text("hub".into()),
                    Value::Text("https://sync.example/v1".into()),
                ),
                (
                    Value::Text("ticket".into()),
                    Value::Text("header.payload.signature".into()),
                ),
                (
                    Value::Text("expires_at".into()),
                    Value::Integer((NOW + 600).into()),
                ),
            ]),
            signature: [0u8; 64],
        };
        let mut ticket = ticket;
        ticket.signature = ticket.signature(&server_fixture.signing).unwrap();
        send_frame(&mut socket, reyin_connect::wire::message_frame(&ticket)).await;

        // 4. ping is answered with pong.
        send_frame(&mut socket, ping_frame(Some(&[1, 2, 3]))).await;
        let (kind, pong) = read_frame(&mut socket).await;
        assert_eq!(kind, "pong");
        assert_eq!(
            body_field(&pong, "nonce"),
            Some(&Value::Bytes(vec![1, 2, 3]))
        );

        // 5. printer query with probe.
        let mut query = server_fixture.envelope(
            "printer.query",
            Value::Map(vec![
                (Value::Text("request".into()), Value::Text("q1".into())),
                (
                    Value::Text("printer_uid".into()),
                    Value::Text(server_printer.clone()),
                ),
                (Value::Text("probe".into()), Value::Bool(true)),
            ]),
            2,
            NOW,
        );
        query.signature = query.signature(&server_fixture.signing).unwrap();
        send_frame(&mut socket, reyin_connect::wire::message_frame(&query)).await;
        let (kind, status) = read_frame(&mut socket).await;
        assert_eq!(kind, "status");
        assert_eq!(text_field(&status, "request").as_deref(), Some("q1"));
        assert!(body_field(&status, "capabilities").is_some());

        // 6. remote settings within the local permission.
        let mut settings = server_fixture.envelope(
            "printer.settings",
            Value::Map(vec![
                (Value::Text("request".into()), Value::Text("s1".into())),
                (
                    Value::Text("printer_uid".into()),
                    Value::Text(server_printer.clone()),
                ),
                (
                    Value::Text("settings".into()),
                    Value::Map(vec![
                        (
                            Value::Text("width_um".into()),
                            Value::Integer(50_000.into()),
                        ),
                        (
                            Value::Text("darkness_pct".into()),
                            Value::Integer(20.into()),
                        ),
                    ]),
                ),
            ]),
            3,
            NOW,
        );
        settings.signature = settings.signature(&server_fixture.signing).unwrap();
        send_frame(&mut socket, reyin_connect::wire::message_frame(&settings)).await;
        let (kind, status) = read_frame(&mut socket).await;
        assert_eq!(kind, "status");
        assert_eq!(text_field(&status, "request").as_deref(), Some("s1"));
        assert!(body_field(&status, "error").is_none());

        // 7. policy and CRL pushes.
        let mut policy = server_fixture.envelope(
            "policy",
            Value::Map(vec![(
                Value::Text("policy".into()),
                server_policy(&server_printer).value(),
            )]),
            4,
            NOW,
        );
        policy.signature = policy.signature(&server_fixture.signing).unwrap();
        send_frame(&mut socket, reyin_connect::wire::message_frame(&policy)).await;
        let (crl, crl_signature) = server_fixture.signed_crl(2, NOW + 5, NOW + 3_600, &[]);
        let mut crl_push = server_fixture.envelope(
            "status.crl",
            Value::Map(vec![
                (Value::Text("crl".into()), crl.value()),
                (
                    Value::Text("sig".into()),
                    Value::Bytes(crl_signature.to_vec()),
                ),
            ]),
            5,
            NOW,
        );
        crl_push.signature = crl_push.signature(&server_fixture.signing).unwrap();
        send_frame(&mut socket, reyin_connect::wire::message_frame(&crl_push)).await;

        // 8. native, end-to-end and raster jobs.
        let native = server_fixture.offer_body(
            b"^XA^FO20,20^A0N,30,30^FDrelay^FS^XZ",
            &server_printer,
            "job-native",
            "native",
            NOW + 300,
            vec![(Value::Text("language".into()), Value::Text("zpl".into()))],
        );
        let mut native_offer = server_fixture.envelope("job.offer", native, 6, NOW);
        native_offer.signature = native_offer.signature(&server_fixture.signing).unwrap();
        send_frame(
            &mut socket,
            reyin_connect::wire::message_frame(&native_offer),
        )
        .await;
        let (kind, accept) = read_frame(&mut socket).await;
        assert_eq!(kind, "job.accept");
        assert_eq!(text_field(&accept, "job_id").as_deref(), Some("job-native"));
        let (kind, update) = read_frame(&mut socket).await;
        assert_eq!(kind, "job.update");
        assert_eq!(text_field(&update, "state").as_deref(), Some("completed"));

        let e2e_job = reyin_connect::payload::seal_e2e(
            &server_client,
            &server_fixture.connector.x25519_public(),
            &server_fixture.connector_id,
            &server_printer,
            "job-e2e",
            &png(),
            NOW + 300,
        )
        .unwrap();
        let e2e_body = Value::Map(vec![
            (
                Value::Text("printer_uid".into()),
                Value::Text(server_printer.clone()),
            ),
            (Value::Text("kind".into()), Value::Text("e2e".into())),
            (Value::Text("job_id".into()), Value::Text("job-e2e".into())),
            (
                Value::Text("expires_at".into()),
                Value::Integer((NOW + 300).into()),
            ),
            (
                Value::Text("sender_key_id".into()),
                Value::Text(server_client_key_id.clone()),
            ),
            (Value::Text("e2e".into()), e2e_job.value()),
        ]);
        let mut e2e_offer = server_fixture.envelope("job.offer", e2e_body, 7, NOW);
        e2e_offer.signature = e2e_offer.signature(&server_fixture.signing).unwrap();
        send_frame(&mut socket, reyin_connect::wire::message_frame(&e2e_offer)).await;
        let (kind, accept) = read_frame(&mut socket).await;
        assert_eq!(kind, "job.accept");
        assert_eq!(text_field(&accept, "job_id").as_deref(), Some("job-e2e"));
        let (kind, update) = read_frame(&mut socket).await;
        assert_eq!(kind, "job.update");
        assert_eq!(text_field(&update, "state").as_deref(), Some("completed"));

        let raster = server_fixture.offer_body(
            &png(),
            &server_printer,
            "job-raster",
            "raster",
            NOW + 300,
            Vec::new(),
        );
        let mut raster_offer = server_fixture.envelope("job.offer", raster, 8, NOW);
        raster_offer.signature = raster_offer.signature(&server_fixture.signing).unwrap();
        send_frame(
            &mut socket,
            reyin_connect::wire::message_frame(&raster_offer),
        )
        .await;
        let (kind, accept) = read_frame(&mut socket).await;
        assert_eq!(kind, "job.accept");
        assert_eq!(text_field(&accept, "job_id").as_deref(), Some("job-raster"));
        let (kind, update) = read_frame(&mut socket).await;
        assert_eq!(kind, "job.update");
        assert_eq!(text_field(&update, "state").as_deref(), Some("completed"));

        // 9. job.cancel for a tracked job.
        let mut cancel = server_fixture.envelope(
            "job.cancel",
            Value::Map(vec![(
                Value::Text("job_id".into()),
                Value::Text("job-raster".into()),
            )]),
            9,
            NOW,
        );
        cancel.signature = cancel.signature(&server_fixture.signing).unwrap();
        send_frame(&mut socket, reyin_connect::wire::message_frame(&cancel)).await;
        let (kind, update) = read_frame(&mut socket).await;
        assert_eq!(kind, "job.update");
        assert_eq!(text_field(&update, "job_id").as_deref(), Some("job-raster"));

        tokio::time::sleep(Duration::from_millis(100)).await;
        let _ = socket.close(None).await;
        // Finish the close handshake as a relay does: wait for the connector's own close.
        // Dropping the socket at once resets the connection, and on Windows a reset throws
        // away the close frame the connector has not read yet. Bounded, so a connector that
        // keeps its end open cannot hang the test.
        let drain = async { while let Some(Ok(_)) = socket.next().await {} };
        let _ = tokio::time::timeout(Duration::from_secs(5), drain).await;
    });

    let mut policy = local_policy(&printer_uid);
    policy.allow_native = true;
    policy.allow_raw = true;
    policy.allow_remote_settings = true;
    let mut connector = Connector::open(
        ConnectorConfig {
            relay_url: url::Url::parse(&format!("ws://{address}")).unwrap(),
            root_key: fixture.root.verifying_key(),
            state_dir: dir.path().join("state"),
            policy,
        },
        fixture.connector.clone(),
    )
    .await
    .unwrap();
    connector.trust_e2e_sender(client_key_id, client.verifying_key());
    connector.run_once(&manager, NOW).await.unwrap();
    server.await.unwrap();

    // The settings push before the jobs emits two ZPL setting formats of its
    // own; the three relay jobs are the pages that follow.
    assert!(
        device.printed().len() >= 3,
        "native, e2e and raster printed on the simulator"
    );
    for job_id in ["job-native", "job-e2e", "job-raster"] {
        assert_eq!(
            connector.jobs().get(job_id).map(|job| job.state),
            Some(reyin::JobState::Completed),
            "job {job_id} completed"
        );
    }
    let ticket = connector.sync_ticket().expect("relay ticket stored");
    assert_eq!(ticket.hub, "https://sync.example/v1");
    assert!(connector.jobs().get("job-raster").is_some());
    manager.shutdown().await.unwrap();
}
