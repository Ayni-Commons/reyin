//! Channel-policy tests for the sync client (finding CH-01).
//!
//! The client may reach a hub in plaintext only at a literal loopback address;
//! everything else is refused before any socket call, and a pairing fingerprint
//! never combines with a plaintext URL.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use reyin_sync::client::{KeyStore, MemoryKeyStore, SyncClient};
use reyin_sync::hub::{Hub, HubConfig};
use reyin_sync::pairing::{PairingOffer, parse_uri};
use reyin_sync::store::Store;
use reyin_sync::transport::{ClientTransport, bind_hub, serve_hub};

async fn plaintext_hub() -> std::net::SocketAddr {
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
    tokio::spawn(serve_hub(listener, hub));
    address
}

/// CH-01 reproduction: a plaintext URL that is not a literal loopback address
/// is refused with the channel error before any connection attempt. The hub
/// really listens on loopback, so the name `localhost` and a userinfo trick
/// reach it today and must not.
#[tokio::test]
async fn connect_plaintext_remote_refused() {
    let address = plaintext_hub().await;
    let port = address.port();
    let refused = [
        format!("ws://localhost:{port}/sync"),
        format!("ws://user@127.0.0.1:{port}/sync"),
        format!("ws://127.0.0.1.example.test:{port}/sync"),
        format!("ws://[::ffff:10.0.0.1]:{port}/sync"),
        "ws://203.0.113.7:9/sync".to_string(),
        "ws://example.com/sync".to_string(),
        "http://example.com/sync".to_string(),
        "ftp://example.com/sync".to_string(),
        "example.com".to_string(),
    ];
    for url in refused {
        let error = ClientTransport::connect(&url, None).await.unwrap_err();
        assert!(
            error.to_string().contains("insecure channel"),
            "{url}: unexpected error {error}"
        );
    }
}

/// A pin cannot ride on a plaintext URL, not even a loopback one.
#[tokio::test]
async fn connect_fingerprint_with_ws_refused() {
    let address = plaintext_hub().await;
    let url = format!("ws://{address}/sync");
    let error = ClientTransport::connect(&url, Some([7u8; 32]))
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("insecure channel"),
        "unexpected error {error}"
    );
}

/// The one plaintext exception keeps working: a literal loopback address.
#[tokio::test]
async fn connect_loopback_ws_allowed() {
    let address = plaintext_hub().await;
    ClientTransport::connect(&format!("ws://{address}/sync"), None)
        .await
        .unwrap();
}

/// A scanned pairing URI with a fingerprint and a plaintext hub is an error at
/// parse time (CH-7); it was silently downgraded before.
#[test]
fn fingerprint_without_wss_refused() {
    let offer = PairingOffer::create(1_730_000_000, std::time::Duration::from_secs(300));
    let uri = offer.uri("ws://hub.example:8443", Some([7u8; 32]));
    let error = parse_uri(&uri).unwrap_err();
    assert!(error.to_string().contains("insecure channel"), "{error}");
    let uri = offer.uri("ws://127.0.0.1:8443", Some([7u8; 32]));
    assert!(parse_uri(&uri).is_err());
    let uri = offer.uri("wss://hub.example:8443", Some([7u8; 32]));
    assert!(parse_uri(&uri).is_ok());
}

fn raw_uri(hub_fields: &str, extra: &str) -> String {
    format!(
        "reyin-pair:v1?{hub_fields}&t={}&s={}&k={}{extra}",
        "11".repeat(16),
        "22".repeat(16),
        "33".repeat(32)
    )
}

fn enc(text: &str) -> String {
    url::form_urlencoded::byte_serialize(text.as_bytes()).collect()
}

/// A scanned pairing URI is hostile data: odd schemes, userinfo, repeated fields and
/// look-alike hosts are refused with the channel error, never connected to.
#[test]
fn pairing_uri_hostile_forms_refused() {
    let fp = format!("&fp={}", "44".repeat(32));
    for hub in [
        "ws://example.com",
        "ws://localhost:8484",
        "ws://127.0.0.1.example:8484",
        "ws://user@127.0.0.1:8484",
        "wss://user:pw@hub.example",
        "http://hub.example",
        "ftp://hub.example",
        "javascript:alert(1)",
        "wss://hub.example\\@evil.example",
        "wss://hub.example#frag",
        "wss://[::1",
        "wss://hub.example:0",
        "WS://10.0.0.1",
        "",
    ] {
        for extra in ["", fp.as_str()] {
            let uri = raw_uri(&format!("hub={}", enc(hub)), extra);
            let error = parse_uri(&uri).unwrap_err();
            assert!(
                error.to_string().contains("insecure channel"),
                "{hub:?}: {error}"
            );
        }
    }
    // a repeated field is ambiguous ("last one wins" differs between parsers)
    let uri = raw_uri(
        &format!(
            "hub={}&hub={}",
            enc("wss://good.example"),
            enc("ws://evil.example")
        ),
        "",
    );
    assert!(parse_uri(&uri).is_err());
    let uri = raw_uri(
        &format!("hub={}", enc("wss://good.example")),
        &format!("{fp}{fp}"),
    );
    assert!(parse_uri(&uri).is_err());
    // the well-formed forms still parse
    for (hub, extra) in [
        ("wss://hub.example:8443", fp.as_str()),
        ("wss://hub.example", ""),
        ("ws://127.0.0.1:8484", ""),
        ("ws://[::1]:8484", ""),
    ] {
        let uri = raw_uri(&format!("hub={}", enc(hub)), extra);
        assert!(parse_uri(&uri).is_ok(), "{hub}");
    }
}

/// The admin cannot create an offer that every joiner would refuse.
#[test]
fn pairing_offer_refuses_insecure_hubs_at_creation() {
    let keystore: Arc<dyn KeyStore> = Arc::new(MemoryKeyStore::new());
    let admin =
        SyncClient::create_workspace(Store::open_in_memory().unwrap(), keystore, "admin").unwrap();
    for (hub, fingerprint) in [
        ("ws://hub.lan:8443", None),
        ("ws://localhost:8443", None),
        ("ws://hub.lan:8443", Some([7u8; 32])),
        ("ws://127.0.0.1:8443", Some([7u8; 32])),
        ("wss://user@hub.example", None),
    ] {
        let Err(error) = admin.pairing_offer(hub, fingerprint) else {
            panic!("{hub}: the offer was created");
        };
        assert!(
            matches!(error, reyin_sync::SyncError::InsecureChannel(_)),
            "{hub}: {error:?}"
        );
    }
    assert!(
        admin
            .pairing_offer("wss://hub.example:8443", Some([7u8; 32]))
            .is_ok()
    );
    assert!(admin.pairing_offer("ws://127.0.0.1:8443", None).is_ok());
}

/// Every refusal is the `InsecureChannel` variant and maps to the registry code.
#[tokio::test]
async fn refusals_are_the_insecure_channel_variant_and_map_to_the_registry_code() {
    let error = ClientTransport::connect("ws://example.com/sync", None)
        .await
        .unwrap_err();
    assert!(
        matches!(error, reyin_sync::SyncError::InsecureChannel(_)),
        "{error:?}"
    );
    let model = error.into_model();
    assert_eq!(model.code, reyin_model::ErrorCode::EInsecureChannel);
    assert_eq!(model.code.as_str(), "E_INSECURE_CHANNEL");
    let error = parse_uri(&format!(
        "reyin-pair:v1?hub={}&t={}&s={}&k={}",
        enc("ws://example.com"),
        "11".repeat(16),
        "22".repeat(16),
        "33".repeat(32)
    ))
    .unwrap_err();
    assert!(matches!(error, reyin_sync::SyncError::InsecureChannel(_)));
}
