//! End-to-end pairing and revocation over the real hub transport.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use reyin_sync::client::{KeyStore, MemoryKeyStore, SyncClient};
use reyin_sync::codec::{Frame, Role};
use reyin_sync::crypto::DeviceKeys;
use reyin_sync::hub::{Hub, HubConfig};
use reyin_sync::ids::{DeviceId, ItemId};
use reyin_sync::items::Folder;
use reyin_sync::pairing::{begin_join, complete_join, parse_uri, roster_hash};
use reyin_sync::store::{Store, StoredRecord};
use reyin_sync::transport::{ClientTransport, HubServer, bind_hub};

fn folder(name: &str) -> Folder {
    Folder {
        name: name.to_string(),
        parent: None,
        order: "a0".to_string(),
    }
}

#[tokio::test]
async fn pairing_and_revocation_over_websocket() {
    let keystore: Arc<dyn KeyStore> = Arc::new(MemoryKeyStore::new());
    let mut admin = SyncClient::create_workspace(
        Store::open_in_memory().unwrap(),
        Arc::clone(&keystore),
        "admin",
    )
    .unwrap();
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
    let server = HubServer::new(Arc::clone(&hub));
    tokio::spawn(server.serve(listener));

    let url = format!("ws://{address}/sync");
    let mut admin_socket = ClientTransport::connect(&url, None).await.unwrap();
    admin_socket.handshake(&admin).await.unwrap();

    // admin publishes an item and registers a pairing offer
    let item = ItemId::random();
    admin.put(item, &folder("shared")).unwrap();
    admin_socket.push_pending(&mut admin).await.unwrap();
    let (offer, uri, _hash) = admin.pairing_offer(&url, None).unwrap();
    admin_socket
        .send(&admin.pairing_offer_frame(&offer).unwrap())
        .await
        .unwrap();

    // the joiner connects, gets the challenge, and sends the pairing MAC
    let mut joiner_socket = ClientTransport::connect(&url, None).await.unwrap();
    let nonce = match joiner_socket.recv().await.unwrap().unwrap() {
        Frame::Challenge { nonce } => nonce,
        other => panic!("expected challenge, got {other:?}"),
    };
    let parsed = parse_uri(&uri).unwrap();
    let (joining, join_frame) = begin_join(&parsed);
    joiner_socket.send(&join_frame).await.unwrap();

    // the admin receives the pending join, approves it, and seals the workspace
    let pending_frame = admin_socket.recv().await.unwrap().unwrap();
    assert!(matches!(pending_frame, Frame::JoinPending { .. }));
    let pending = admin
        .accept_join_frame(&offer, &pending_frame)
        .unwrap()
        .clone();
    assert_eq!(pending.code, joining.code);
    let (record, sig, sealed) = admin.approve_join(&offer, &pending, Role::Member).unwrap();
    let sealed_frame = Frame::JoinSealed {
        device: pending.device,
        sealed,
        record: record.clone(),
        sig,
    };
    admin_socket.send(&sealed_frame).await.unwrap();
    // the hub returns the updated roster to the admin
    let roster_update = admin_socket.recv().await.unwrap().unwrap();
    admin.apply(vec![roster_update]).unwrap();

    // the joiner opens the sealed workspace and finishes the join
    let received = joiner_socket.recv().await.unwrap().unwrap();
    let (payload, joined_record, joined_sig) = complete_join(&joining, &received).unwrap();
    // the local roster was updated when the hub accepted the sealed join
    let records = admin.roster_stored();
    assert_eq!(roster_hash(&records), payload.roster_hash);
    let before: Vec<StoredRecord> = records
        .iter()
        .filter(|stored| stored.record.device != joined_record.device)
        .cloned()
        .collect();
    let mut joiner = SyncClient::finish_join(
        Store::open_in_memory().unwrap(),
        Arc::clone(&keystore),
        joining,
        payload,
        joined_record,
        joined_sig,
        before,
    )
    .unwrap();

    // the same socket continues with an authenticated hello
    joiner_socket.send(&joiner.hello(&nonce)).await.unwrap();
    joiner_socket.send(&joiner.pull_request()).await.unwrap();
    let response = joiner_socket.recv().await.unwrap().unwrap();
    joiner.apply(vec![response]).unwrap();
    let read: Folder = joiner.get(item).unwrap();
    assert_eq!(read, folder("shared"));
    assert_eq!(admin.roster().len(), 2);
    // the admin already knows the new member, so its change converges
    let mut edited = folder("shared");
    edited.order = "b1".to_string();
    joiner.put(item, &edited).unwrap();
    joiner_socket.push_pending(&mut joiner).await.unwrap();
    admin_socket.pull(&mut admin).await.unwrap();
    let admin_copy: Folder = admin.get(item).unwrap();
    assert_eq!(admin_copy, edited);

    // key rotation is acknowledged before the admin commits the new epoch
    let (rotation, new_key) = admin.rotate_keys().unwrap().unwrap();
    admin_socket
        .rotate(&mut admin, rotation, new_key)
        .await
        .unwrap();
    assert_eq!(admin.workspace_info().epoch, 2);
    joiner_socket.pull(&mut joiner).await.unwrap();
    assert_eq!(joiner.workspace_info().epoch, 2);
    let mut epoch_two = folder("shared");
    epoch_two.order = "epoch-2".to_string();
    joiner.put(item, &epoch_two).unwrap();
    joiner_socket.push_pending(&mut joiner).await.unwrap();
    admin_socket.pull(&mut admin).await.unwrap();
    let admin_epoch_two: Folder = admin.get(item).unwrap();
    assert_eq!(admin_epoch_two, epoch_two);

    // roster fan-out arriving while the joiner pulls is applied, not dropped
    let third_keys = DeviceKeys::random();
    let third = DeviceId::random();
    let (third_record, third_sig) = admin
        .sign_record(
            third,
            third_keys.ed25519_public(),
            third_keys.x25519_public(),
            Role::Member,
        )
        .unwrap();
    let third_record_for_client = third_record.clone();
    admin_socket
        .send(&Frame::RosterPut {
            record: third_record,
            sig: third_sig,
        })
        .await
        .unwrap();
    let roster_update = admin_socket.recv().await.unwrap().unwrap();
    admin.apply(vec![roster_update]).unwrap();
    joiner_socket.pull(&mut joiner).await.unwrap();
    joiner_socket.pull(&mut joiner).await.unwrap();
    assert_eq!(joiner.roster().len(), 3);
    assert_eq!(admin.roster().len(), 3);

    // a device that was offline during a rotation catches up from the hub state
    let mut third_client = SyncClient::from_parts(
        Store::open_in_memory().unwrap(),
        third_keys,
        third,
        admin.workspace_info().id,
        admin.workspace_key(),
        admin.workspace_info().root_ed25519,
        admin.roster_stored(),
    )
    .unwrap();
    let (rotation, new_key) = admin.rotate_keys().unwrap().unwrap();
    admin_socket
        .rotate(&mut admin, rotation, new_key)
        .await
        .unwrap();
    let mut third_socket = ClientTransport::connect(&url, None).await.unwrap();
    third_socket.handshake(&third_client).await.unwrap();
    third_socket.sync_state(&mut third_client).await.unwrap();
    assert_eq!(third_client.workspace_info().epoch, 3);
    assert_eq!(third_client.roster().len(), 3);
    assert_eq!(
        third_record_for_client.device,
        third_client.workspace_info().device
    );
    joiner_socket.pull(&mut joiner).await.unwrap();
    assert_eq!(joiner.workspace_info().epoch, 3);

    // revocation is fanned out to the connected member, who is then refused
    let revoke = admin.revoke_device(joiner.device_id()).unwrap();
    admin_socket.send(&revoke).await.unwrap();
    let fanned = joiner_socket.recv().await.unwrap().unwrap();
    assert!(matches!(fanned, Frame::Revoke { .. }));
    joiner.apply(vec![fanned]).unwrap();
    assert!(joiner.is_revoked(joiner.device_id()));
    joiner_socket.send(&joiner.pull_request()).await.unwrap();
    match joiner_socket.recv().await {
        Err(_) | Ok(None) | Ok(Some(Frame::Error { .. })) => {}
        Ok(Some(other)) => panic!("unexpected frame after revocation: {other:?}"),
    }
}
