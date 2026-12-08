//! End-to-end WebSocket test: real client transport against the hub server.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use reyin_sync::client::{KeyStore, MemoryKeyStore, SyncClient};
use reyin_sync::codec::Frame;
use reyin_sync::hub::{Hub, HubConfig};
use reyin_sync::ids::{DeviceId, ItemId};
use reyin_sync::items::Folder;
use reyin_sync::store::Store;
use reyin_sync::transport::{ClientTransport, bind_hub, serve_hub};

fn folder(name: &str) -> Folder {
    Folder {
        name: name.to_string(),
        parent: None,
        order: "a0".to_string(),
    }
}

#[tokio::test]
async fn websocket_clients_converge_through_the_hub() {
    let keystore: Arc<dyn KeyStore> = Arc::new(MemoryKeyStore::new());
    let admin_store = Store::open_in_memory().unwrap();
    let mut admin = SyncClient::create_workspace(admin_store, keystore, "admin").unwrap();
    let info = admin.workspace_info();

    let hub_store = Store::open_in_memory().unwrap();
    for stored in admin.roster_stored() {
        hub_store.put_roster_record(&stored).unwrap();
    }
    let hub = Arc::new(
        Hub::open(
            hub_store,
            HubConfig {
                workspace_id: info.id,
                root_ed25519: info.root_ed25519,
                counter_block_max: 1000,
                lease_seconds: 60,
            },
        )
        .unwrap(),
    );
    let listener = bind_hub("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(serve_hub(listener, Arc::clone(&hub)));

    let url = format!("ws://{address}/sync");
    let mut admin_socket = ClientTransport::connect(&url, None).await.unwrap();
    admin_socket.handshake(&admin).await.unwrap();

    let item = ItemId::random();
    admin.put(item, &folder("shared")).unwrap();
    admin_socket.push_pending(&mut admin).await.unwrap();
    admin_socket.pull(&mut admin).await.unwrap();

    // the admin signs and installs a member, and the hub accepts the record
    let member_keys = reyin_sync::crypto::DeviceKeys::random();
    let member_id = DeviceId::random();
    let (member_record, member_sig) = admin
        .sign_record(
            member_id,
            member_keys.ed25519_public(),
            member_keys.x25519_public(),
            reyin_sync::codec::Role::Member,
        )
        .unwrap();
    admin
        .install_roster_record(member_record.clone(), member_sig)
        .unwrap();
    admin_socket
        .send(&Frame::RosterPut {
            record: member_record,
            sig: member_sig,
        })
        .await
        .unwrap();
    let _ = admin_socket.recv().await.unwrap();

    let mut member = SyncClient::from_parts(
        Store::open_in_memory().unwrap(),
        member_keys,
        member_id,
        info.id,
        admin.workspace_payload().workspace,
        info.root_ed25519,
        admin.roster_stored(),
    )
    .unwrap();
    let member_socket = ClientTransport::connect(&url, None).await;
    let mut member_socket = member_socket.unwrap();
    member_socket.handshake(&member).await.unwrap();
    member_socket.pull(&mut member).await.unwrap();
    let received: Folder = member.get(item).unwrap();
    assert_eq!(received, folder("shared"));

    // the member edits and the admin converges
    member.put(item, &folder("from-member")).unwrap();
    member_socket.push_pending(&mut member).await.unwrap();
    admin_socket.pull(&mut admin).await.unwrap();
    let admin_copy: Folder = admin.get(item).unwrap();
    assert_eq!(admin_copy, folder("from-member"));
}

#[tokio::test]
async fn unauthenticated_clients_are_rejected() {
    let keystore: Arc<dyn KeyStore> = Arc::new(MemoryKeyStore::new());
    let admin_store = Store::open_in_memory().unwrap();
    let admin = SyncClient::create_workspace(admin_store, keystore, "admin").unwrap();
    let info = admin.workspace_info();
    let hub_store = Store::open_in_memory().unwrap();
    for stored in admin.roster_stored() {
        hub_store.put_roster_record(&stored).unwrap();
    }
    let hub = Arc::new(
        Hub::open(
            hub_store,
            HubConfig {
                workspace_id: info.id,
                root_ed25519: info.root_ed25519,
                counter_block_max: 1000,
                lease_seconds: 60,
            },
        )
        .unwrap(),
    );
    let listener = bind_hub("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(serve_hub(listener, Arc::clone(&hub)));

    // a client with keys that are not in the roster cannot handshake
    let stranger_store = Store::open_in_memory().unwrap();
    let stranger = SyncClient::from_parts(
        stranger_store,
        reyin_sync::crypto::DeviceKeys::random(),
        DeviceId::random(),
        info.id,
        admin.workspace_payload().workspace,
        info.root_ed25519,
        admin.roster_stored(),
    )
    .unwrap();
    let mut socket = ClientTransport::connect(&format!("ws://{address}/sync"), None)
        .await
        .unwrap();
    // handshake sends hello; the hub responds with error then closes
    let _ = socket.handshake(&stranger).await;
    match socket.recv().await {
        Err(_) | Ok(None) | Ok(Some(Frame::Error { .. })) => {}
        Ok(Some(other)) => panic!("unexpected frame: {other:?}"),
    }
}

#[tokio::test]
async fn snapshot_state_recovery_after_sync_state() {
    let keystore: Arc<dyn KeyStore> = Arc::new(MemoryKeyStore::new());
    let admin_store = Store::open_in_memory().unwrap();
    let mut admin = SyncClient::create_workspace(admin_store, keystore, "admin").unwrap();
    let info = admin.workspace_info();
    let hub_store = Store::open_in_memory().unwrap();
    for stored in admin.roster_stored() {
        hub_store.put_roster_record(&stored).unwrap();
    }
    let hub = Arc::new(
        Hub::open(
            hub_store,
            HubConfig {
                workspace_id: info.id,
                root_ed25519: info.root_ed25519,
                counter_block_max: 1000,
                lease_seconds: 60,
            },
        )
        .unwrap(),
    );
    let listener = bind_hub("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(serve_hub(listener, Arc::clone(&hub)));
    let url = format!("ws://{address}/sync");

    let mut admin_socket = ClientTransport::connect(&url, None).await.unwrap();
    admin_socket.handshake(&admin).await.unwrap();
    let item = ItemId::random();
    admin.put(item, &folder("snapshot-item")).unwrap();
    admin_socket.push_pending(&mut admin).await.unwrap();
    admin_socket.pull(&mut admin).await.unwrap();

    let member_keys = reyin_sync::crypto::DeviceKeys::random();
    let member_id = DeviceId::random();
    let (member_record, member_sig) = admin
        .sign_record(
            member_id,
            member_keys.ed25519_public(),
            member_keys.x25519_public(),
            reyin_sync::codec::Role::Member,
        )
        .unwrap();
    admin
        .install_roster_record(member_record.clone(), member_sig)
        .unwrap();
    admin_socket
        .send(&Frame::RosterPut {
            record: member_record,
            sig: member_sig,
        })
        .await
        .unwrap();
    let _ = admin_socket.recv().await.unwrap();

    // the member starts with no roster, as if it had not run sync_state yet
    let mut member = SyncClient::from_parts(
        Store::open_in_memory().unwrap(),
        member_keys,
        member_id,
        info.id,
        admin.workspace_key(),
        info.root_ed25519,
        Vec::new(),
    )
    .unwrap();
    let mut member_socket = ClientTransport::connect(&url, None).await.unwrap();
    member_socket.handshake(&member).await.unwrap();

    let snapshot = admin.upload_snapshot(item).unwrap();
    let admin_session = reyin_sync::hub::Session {
        device: admin.device_id(),
        role: reyin_sync::codec::Role::Admin,
    };
    hub.handle(&admin_session, snapshot).unwrap();
    let member_session = reyin_sync::hub::Session {
        device: member_id,
        role: reyin_sync::codec::Role::Member,
    };
    let frames = hub
        .handle(&member_session, Frame::Pull { since: 0 })
        .unwrap();
    assert!(
        frames
            .iter()
            .any(|frame| matches!(frame, Frame::SnapshotData { .. })),
        "hub did not return the snapshot: {frames:?}"
    );

    // a transient snapshot asks the host to run sync_state before pulling again
    let error = member_socket.pull(&mut member).await.unwrap_err();
    assert_eq!(
        member.cursor(),
        0,
        "the failed pull must not advance the cursor"
    );
    assert!(
        error.to_string().contains("sync_state"),
        "expected the recoverable state error, got {error}"
    );
    member_socket.sync_state(&mut member).await.unwrap();
    assert_eq!(
        member.cursor(),
        0,
        "sync_state must not apply queued changes"
    );
    member_socket.pull(&mut member).await.unwrap();
    assert!(
        member.cursor() > 0,
        "the successful pull advances the cursor"
    );
    let read: Folder = member.get(item).unwrap();
    assert_eq!(read.name, "snapshot-item");
}

#[tokio::test]
async fn ticket_auth_gates_the_hub_connection() {
    use ed25519_dalek::{Signer, SigningKey, Verifier};
    use reyin_sync::SyncError;
    use reyin_sync::ids::WorkspaceId;
    use reyin_sync::verify::{TicketClaims, TicketPurpose, VerifyTicket};
    use serde_json::json;
    use sha2::{Digest, Sha256};

    /// A test verifier, defined in this file only: a ticket is
    /// `<claims JSON as hex>.<signature as hex>`, signed with one issuer key.
    #[derive(Debug)]
    struct SignedTestVerifier {
        issuer: ed25519_dalek::VerifyingKey,
    }

    impl VerifyTicket for SignedTestVerifier {
        fn verify(
            &self,
            ticket: &str,
            _device_ed25519: &[u8; 32],
            _now: i64,
            _expected_workspace: Option<WorkspaceId>,
        ) -> Result<TicketClaims, SyncError> {
            let refuse = |why: &str| SyncError::Auth(format!("test ticket: {why}"));
            let (payload, signature) = ticket
                .split_once('.')
                .ok_or_else(|| refuse("no signature"))?;
            let payload = hex::decode(payload).map_err(|_| refuse("payload"))?;
            let signature: [u8; 64] = hex::decode(signature)
                .ok()
                .and_then(|bytes| bytes.try_into().ok())
                .ok_or_else(|| refuse("signature"))?;
            self.issuer
                .verify(&payload, &ed25519_dalek::Signature::from_bytes(&signature))
                .map_err(|_| refuse("bad signature"))?;
            let claims: serde_json::Value =
                serde_json::from_slice(&payload).map_err(|_| refuse("claims"))?;
            let subject: [u8; 32] = claims["sub"]
                .as_str()
                .and_then(|text| hex::decode(text).ok())
                .and_then(|bytes| bytes.try_into().ok())
                .ok_or_else(|| refuse("sub"))?;
            Ok(TicketClaims {
                purpose: TicketPurpose::Member,
                jti: claims["jti"]
                    .as_str()
                    .ok_or_else(|| refuse("jti"))?
                    .to_string(),
                expires_at: claims["exp"].as_i64().ok_or_else(|| refuse("exp"))?,
                workspace: claims["ws"]
                    .as_str()
                    .map(str::parse)
                    .transpose()
                    .map_err(|_| refuse("ws"))?,
                subject,
            })
        }
    }

    let keystore: Arc<dyn KeyStore> = Arc::new(MemoryKeyStore::new());
    let admin_store = Store::open_in_memory().unwrap();
    let mut admin = SyncClient::create_workspace(admin_store, keystore, "admin").unwrap();
    let info = admin.workspace_info();
    let hub_store = Store::open_in_memory().unwrap();
    for stored in admin.roster_stored() {
        hub_store.put_roster_record(&stored).unwrap();
    }
    let listener = bind_hub("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let issuer = SigningKey::from_bytes(&[11u8; 32]);
    let verifier = Arc::new(SignedTestVerifier {
        issuer: issuer.verifying_key(),
    });
    let hub = Arc::new(
        Hub::open(
            hub_store,
            HubConfig {
                workspace_id: info.id,
                root_ed25519: info.root_ed25519,
                counter_block_max: 1000,
                lease_seconds: 60,
            },
        )
        .unwrap()
        .with_ticket_verifier(verifier),
    );
    tokio::spawn(serve_hub(listener, Arc::clone(&hub)));

    let digest = Sha256::digest(admin.ed25519_public());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let claims = json!({
        "sub": hex::encode(digest),
        "ws": info.id.to_string(),
        "jti": "test-ticket",
        "exp": now + 600
    });
    let payload = serde_json::to_vec(&claims).unwrap();
    let signature = issuer.sign(&payload);
    let ticket = format!(
        "{}.{}",
        hex::encode(&payload),
        hex::encode(signature.to_bytes())
    );

    let url = format!("ws://{address}/sync");
    let mut with_ticket = ClientTransport::connect(&url, None).await.unwrap();
    admin.set_ticket(Some(ticket.clone()));
    with_ticket.handshake(&admin).await.unwrap();
    with_ticket.pull(&mut admin).await.unwrap();

    let mut without = ClientTransport::connect(&url, None).await.unwrap();
    without.handshake(&admin).await.unwrap();
    let result = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        without.send(&Frame::Pull { since: 0 }).await?;
        without.recv().await
    })
    .await;
    let outcome = result.ok().and_then(|inner| inner.ok());
    assert!(outcome.is_none() || matches!(outcome, Some(Some(Frame::Error { .. }))));
}
