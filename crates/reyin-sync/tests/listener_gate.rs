//! The hub listener gate (CH-11, SRV-1).
//!
//! `bind_hub` is the plaintext hub listener: it binds only a literal loopback
//! address. A listener on any other address must carry TLS 1.3 (`serve_tls`).

#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use reyin_sync::client::{KeyStore, MemoryKeyStore, SyncClient};
use reyin_sync::hub::{Hub, HubConfig};
use reyin_sync::store::Store;
use reyin_sync::transport::{HubServer, bind_hub, bind_hub_tls};

#[tokio::test]
async fn bind_hub_refuses_non_loopback_without_tls() {
    for address in [
        "0.0.0.0:0",
        "[::]:0",
        "10.0.0.1:8640",
        "192.0.2.1:8640",
        "[::ffff:10.0.0.1]:8640",
        "[2001:db8::1]:8640",
        // a name is never resolved to decide
        "localhost:0",
        "hub.example:8640",
        "not an address",
    ] {
        let result = bind_hub(address).await;
        assert!(result.is_err(), "{address} was bound in plaintext");
    }
}

#[tokio::test]
async fn bind_hub_binds_literal_loopback() {
    for address in ["127.0.0.1:0", "[::1]:0"] {
        let listener = bind_hub(address)
            .await
            .unwrap_or_else(|e| panic!("{address}: {e}"));
        assert!(
            listener
                .local_addr()
                .unwrap()
                .ip()
                .to_canonical()
                .is_loopback()
        );
    }
}

fn hub() -> Arc<Hub> {
    let keystore: Arc<dyn KeyStore> = Arc::new(MemoryKeyStore::new());
    let admin =
        SyncClient::create_workspace(Store::open_in_memory().unwrap(), keystore, "admin").unwrap();
    let info = admin.workspace_info();
    let store = Store::open_in_memory().unwrap();
    for stored in admin.roster_stored() {
        store.put_roster_record(&stored).unwrap();
    }
    Arc::new(
        Hub::open(
            store,
            HubConfig {
                workspace_id: info.id,
                root_ed25519: info.root_ed25519,
                counter_block_max: 1000,
                lease_seconds: 60,
            },
        )
        .unwrap(),
    )
}

/// A listener for a non-loopback address exists only for TLS, and the plaintext
/// `serve` refuses it even when other code bound it.
#[tokio::test]
async fn plaintext_serve_refuses_a_non_loopback_listener() {
    let listener = bind_hub_tls("0.0.0.0:0").await.unwrap();
    assert!(!listener.local_addr().unwrap().ip().is_loopback());
    let error = HubServer::new(hub())
        .serve(listener)
        .await
        .expect_err("plaintext was served on a wildcard listener");
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);

    // a listener bound by other code is checked as well
    let raw = tokio::net::TcpListener::bind("0.0.0.0:0").await.unwrap();
    assert!(HubServer::new(hub()).serve(raw).await.is_err());
    let raw = tokio::net::TcpListener::bind("[::]:0").await.unwrap();
    assert!(HubServer::new(hub()).serve(raw).await.is_err());
}

/// The TLS listener binds literal addresses only; names are never resolved.
#[tokio::test]
async fn bind_hub_tls_takes_literal_addresses_only() {
    assert!(bind_hub_tls("localhost:0").await.is_err());
    assert!(bind_hub_tls("hub.example:8640").await.is_err());
    assert!(bind_hub_tls("not an address").await.is_err());
    assert!(bind_hub_tls("[::]:0").await.is_ok());
}

/// The refusal carries the registry code in its text.
#[tokio::test]
async fn bind_hub_refusal_names_the_channel_error() {
    let error = bind_hub("0.0.0.0:0").await.unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    assert!(error.to_string().contains("E_INSECURE_CHANNEL"), "{error}");
}
