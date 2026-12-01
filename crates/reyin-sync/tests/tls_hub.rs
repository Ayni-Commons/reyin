//! TLS hub test: self-signed certificate pinned by the pairing fingerprint.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use reyin_sync::client::{KeyStore, MemoryKeyStore, SyncClient};
use reyin_sync::hub::{Hub, HubConfig};
use reyin_sync::store::Store;
use reyin_sync::transport::{ClientTransport, HubServer, bind_hub, server_tls_config};
use sha2::{Digest, Sha256};

#[tokio::test]
async fn pinned_tls_hub_accepts_the_matching_fingerprint_only() {
    let keystore: Arc<dyn KeyStore> = Arc::new(MemoryKeyStore::new());
    let admin =
        SyncClient::create_workspace(Store::open_in_memory().unwrap(), keystore, "admin").unwrap();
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

    let certified = rcgen::generate_simple_self_signed(vec!["reyin-hub".to_string()]).unwrap();
    let certificate = certified.cert.der().to_vec();
    let fingerprint: [u8; 32] = Sha256::digest(&certificate).into();
    let tls = server_tls_config(certificate, certified.key_pair.serialize_der()).unwrap();

    let listener = bind_hub("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = HubServer::new(Arc::clone(&hub));
    tokio::spawn(server.serve_tls(listener, tls));

    let url = format!("wss://{address}/sync");
    let mut socket = ClientTransport::connect(&url, Some(fingerprint))
        .await
        .unwrap();
    socket.handshake(&admin).await.unwrap();

    // a different fingerprint refuses the connection
    let mut wrong = fingerprint;
    wrong[0] ^= 1;
    assert!(ClientTransport::connect(&url, Some(wrong)).await.is_err());
}

#[tokio::test]
async fn hub_rejects_connections_without_the_subprotocol() {
    let keystore: Arc<dyn KeyStore> = Arc::new(MemoryKeyStore::new());
    let admin =
        SyncClient::create_workspace(Store::open_in_memory().unwrap(), keystore, "admin").unwrap();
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
    tokio::spawn(HubServer::new(hub).serve(listener));
    // a raw WebSocket client without the subprotocol is refused by the upgrade
    let result = tokio_tungstenite::connect_async(format!("ws://{address}/sync")).await;
    assert!(result.is_err());
}
