//! Service integration: sync hub/client, IPP server, blocking facade and the
//! C ABI smoke in one process.
//!
//! Enable with features: ipp-server sync hub sim drivers-zpl blocking.
#![cfg(all(
    feature = "ipp-server",
    feature = "sync",
    feature = "hub",
    feature = "sim",
    feature = "drivers-zpl",
    feature = "blocking"
))]
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use reyin::sync::client::{KeyStore, MemoryKeyStore, SyncClient};
use reyin::sync::codec::{Frame, Role};
use reyin::sync::hub::{Hub, HubConfig};
use reyin::sync::ids::{DeviceId, ItemId};
use reyin::sync::items::Folder;
use reyin::sync::store::Store;
use reyin::sync::transport::{ClientTransport, bind_hub, serve_hub};
use reyin_ipp::codec::{Attribute, Group, Request, Value, Version, encode_request};
use reyin_sim::{Emulator, SimDevice, SimProvider};

struct AbortOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn folder(name: &str) -> Folder {
    Folder {
        name: name.to_string(),
        parent: None,
        order: "a0".to_string(),
    }
}

fn get_printer_request(slug: &str) -> Vec<u8> {
    let request = Request {
        version: Version::V2_0,
        operation: 0x000B,
        request_id: 3,
        groups: vec![(
            Group::Operation,
            vec![
                Attribute {
                    name: "attributes-charset".into(),
                    values: vec![Value::Charset("utf-8".into())],
                },
                Attribute {
                    name: "attributes-natural-language".into(),
                    values: vec![Value::NaturalLanguage("en".into())],
                },
                Attribute {
                    name: "printer-uri".into(),
                    values: vec![Value::Uri(format!("ipp://127.0.0.1/ipp/print/{slug}"))],
                },
            ],
        )],
        document_offset: 0,
    };
    encode_request(&request).unwrap()
}

async fn run_integration() {
    // --- sync client + real hub over WebSocket ---------------------------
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
    let _hub_task = AbortOnDrop(tokio::spawn(serve_hub(listener, Arc::clone(&hub))));
    let url = format!("ws://{address}/sync");

    let mut admin_socket = ClientTransport::connect(&url, None).await.unwrap();
    admin_socket.handshake(&admin).await.unwrap();
    let item = ItemId::random();
    admin.put(item, &folder("synced")).unwrap();
    admin_socket.push_pending(&mut admin).await.unwrap();
    admin_socket.pull(&mut admin).await.unwrap();

    let member_keys = reyin::sync::crypto::DeviceKeys::random();
    let member_id = DeviceId::random();
    let (member_record, member_sig) = admin
        .sign_record(
            member_id,
            member_keys.ed25519_public(),
            member_keys.x25519_public(),
            Role::Member,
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
        admin.workspace_key(),
        info.root_ed25519,
        admin.roster_stored(),
    )
    .unwrap();
    let mut member_socket = ClientTransport::connect(&url, None).await.unwrap();
    member_socket.handshake(&member).await.unwrap();
    member_socket.pull(&mut member).await.unwrap();
    let synced: Folder = member.get(item).unwrap();
    assert_eq!(synced.name, "synced");

    // --- IPP server, HTTP request and blocking facade in the same runtime -
    let directory = tempfile::tempdir().unwrap();
    let device = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "services");
    let provider = SimProvider::new();
    provider.add(device);
    let manager = reyin::Manager::builder()
        .data_dir(directory.path())
        .driver(Arc::new(reyin_driver_zpl::ZplDriver))
        .transport(Arc::new(provider))
        .build()
        .await
        .unwrap();
    manager.discover(Duration::from_millis(50)).await.unwrap();
    let config = reyin::ipp::IppConfig {
        bind: vec!["127.0.0.1:0".parse().unwrap()],
        ..reyin::ipp::IppConfig::default()
    };
    assert!(matches!(config.tls, reyin::ipp::TlsMode::Disabled));
    assert!(matches!(config.dns_sd, reyin::ipp::DnsSdMode::Off));
    let server = reyin::ipp::serve(manager, config).await.unwrap();
    let queues = server.queues();
    assert!(!queues.is_empty());
    let slug = queues[0].slug.clone();
    let address = server.addrs()[0];
    let body = get_printer_request(&slug);
    let head = format!(
        "POST /ipp/print/{slug} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/ipp\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    tokio::io::AsyncWriteExt::write_all(&mut stream, head.as_bytes())
        .await
        .unwrap();
    tokio::io::AsyncWriteExt::write_all(&mut stream, &body)
        .await
        .unwrap();
    let mut response = Vec::new();
    tokio::io::AsyncReadExt::read_to_end(&mut stream, &mut response)
        .await
        .unwrap();
    let split = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    let ipp = &response[split..];
    assert_eq!(u16::from_be_bytes([ipp[2], ipp[3]]), 0x0000);

    // blocking facade runs its own worker runtime while the hub AND the IPP
    // server are still live; the server is stopped only afterwards.
    let blocking_dir = tempfile::tempdir().unwrap();
    let blocking_device = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "services-blocking");
    let blocking_provider = SimProvider::new();
    blocking_provider.add(blocking_device);
    let builder = reyin::Manager::builder()
        .data_dir(blocking_dir.path())
        .driver(Arc::new(reyin_driver_zpl::ZplDriver))
        .transport(Arc::new(blocking_provider));
    let (manager, printers) = tokio::task::block_in_place(|| {
        let manager = reyin::blocking::Manager::from_builder(builder).unwrap();
        let printers = manager.discover(Duration::from_millis(50)).unwrap();
        (manager, printers)
    });
    assert!(!printers.is_empty());
    tokio::task::block_in_place(|| manager.shutdown()).unwrap();
    server.stop().await.unwrap();

    // ABI smoke: the C surface linked into the same build answers version 1.0
    assert_eq!(reyin_ffi::reyin_abi_version(), 0x1_0000);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sync_services_ipp_blocking_and_ffi_run_together() {
    tokio::time::timeout(Duration::from_secs(30), run_integration())
        .await
        .expect("the service integration timed out");
}
