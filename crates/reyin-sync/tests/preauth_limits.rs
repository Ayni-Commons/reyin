//! The hub's pre-authentication pool (SE-4 M1): idle sockets and pending
//! pairings cannot lock a paired device out. The pre-auth byte budget is
//! tested on its stream wrapper, in `transport.rs`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use reyin_sync::client::{KeyStore, MemoryKeyStore, SyncClient};
use reyin_sync::codec::Frame;
use reyin_sync::hub::{Hub, HubConfig, MAX_PENDING_JOINS};
use reyin_sync::ids::ItemId;
use reyin_sync::items::Folder;
use reyin_sync::pairing::{begin_join, parse_uri};
use reyin_sync::store::Store;
use reyin_sync::transport::{ClientTransport, bind_hub, serve_hub};
use tokio::io::AsyncReadExt as _;
use tokio::net::TcpStream;
use tokio::time::timeout;

/// Every step of a test is bounded: nothing here waits for a hub timeout.
const BOUND: Duration = Duration::from_secs(10);
/// Pairing seats of the hub's pre-auth pool (`PAIRING_SEATS`, private).
const PAIRING_SEATS: usize = 32;

/// Open `count` TCP connections that never send a byte.
async fn idle_sockets(address: SocketAddr, count: usize) -> Vec<TcpStream> {
    timeout(BOUND, async {
        let mut idle = Vec::new();
        for _ in 0..count {
            idle.push(TcpStream::connect(address).await.unwrap());
            // Let the hub accept it before the next one.
            tokio::task::yield_now().await;
        }
        idle
    })
    .await
    .expect("idle connections opened in time")
}

/// An admin client and the address of a plaintext loopback hub serving it.
async fn hub_with_admin() -> (SyncClient, SocketAddr) {
    let keystore: Arc<dyn KeyStore> = Arc::new(MemoryKeyStore::new());
    let admin =
        SyncClient::create_workspace(Store::open_in_memory().unwrap(), keystore, "admin").unwrap();
    let info = admin.workspace_info();
    let hub_store = Store::open_in_memory().unwrap();
    for stored in admin.roster_stored() {
        hub_store.put_roster_record(&stored).unwrap();
    }
    let config = HubConfig {
        workspace_id: info.id,
        root_ed25519: info.root_ed25519,
        counter_block_max: 1000,
        lease_seconds: 60,
    };
    let hub = Arc::new(Hub::open(hub_store, config).unwrap());
    let listener = bind_hub("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(serve_hub(listener, hub));
    (admin, address)
}

#[tokio::test]
async fn idle_connections_do_not_lock_out_an_authenticated_device() {
    let (mut admin, address) = hub_with_admin().await;
    let mut idle = idle_sockets(address, 256).await;

    timeout(BOUND, async {
        let url = format!("ws://{address}/sync");
        let mut socket = ClientTransport::connect(&url, None).await.unwrap();
        socket.handshake(&admin).await.unwrap();
        // A change larger than the pre-auth byte budget passes once the
        // device has authenticated: the session bound applies.
        let big = Folder {
            name: "x".repeat(200 * 1024),
            parent: None,
            order: "a0".to_string(),
        };
        let item = ItemId::random();
        admin.put(item, &big).unwrap();
        socket.push_pending(&mut admin).await.unwrap();
        socket.pull(&mut admin).await.unwrap();
        assert_eq!(admin.get::<Folder>(item).unwrap(), big);
    })
    .await
    .expect("the device connected while 256 idle sockets were open");

    // The oldest idle socket was evicted; the newest one is still held.
    let mut byte = [0u8; 1];
    let oldest = timeout(BOUND, idle[0].read(&mut byte)).await.unwrap();
    assert!(matches!(oldest, Ok(0) | Err(_)), "{oldest:?}");
    let newest = timeout(Duration::from_millis(100), idle[255].read(&mut byte)).await;
    assert!(newest.is_err(), "the newest idle socket was closed");
}

#[tokio::test]
async fn pending_pairings_do_not_lock_out_a_paired_device() {
    let (mut admin, address) = hub_with_admin().await;
    let url = format!("ws://{address}/sync");
    let mut admin_socket = timeout(BOUND, async {
        let mut socket = ClientTransport::connect(&url, None).await.unwrap();
        socket.handshake(&admin).await.unwrap();
        socket
    })
    .await
    .unwrap();
    let (offer, uri, _) = admin.pairing_offer(&url, None).unwrap();
    let parsed = parse_uri(&uri).unwrap();

    let _joiners = timeout(BOUND, async {
        admin_socket
            .send(&admin.pairing_offer_frame(&offer).unwrap())
            .await
            .unwrap();
        // A round trip: the hub has registered the offer.
        admin_socket.pull(&mut admin).await.unwrap();
        // As many joiners as the hub allows pending joins; only the pairing
        // seats are held, and the admin sees exactly those.
        let mut joiners = Vec::new();
        for _ in 0..MAX_PENDING_JOINS {
            let mut socket = ClientTransport::connect(&url, None).await.unwrap();
            let _challenge = socket.recv().await.unwrap();
            socket.send(&begin_join(&parsed).1).await.unwrap();
            joiners.push(socket);
        }
        let mut pending = 0;
        while pending < PAIRING_SEATS {
            if let Frame::JoinPending { .. } = admin_socket.recv().await.unwrap().unwrap() {
                pending += 1;
            }
        }
        joiners
    })
    .await
    .expect("the pairing seats filled");

    // Idle sockets take every other seat of the pool.
    let _idle = idle_sockets(address, 64).await;

    timeout(BOUND, async {
        let mut socket = ClientTransport::connect(&url, None).await.unwrap();
        socket.handshake(&admin).await.unwrap();
        socket.pull(&mut admin).await.unwrap();
    })
    .await
    .expect("the paired device connected while pairings were pending");
}
