//! Postgres backend parity tests.
//!
//! Run with a disposable database:
//!   REYIN_POSTGRES_URL=postgres://postgres:reyin@127.0.0.1:55432/postgres \
//!     cargo test -p reyin-sync --features hub-postgres --test postgres_hub
//! Without the variable the test is skipped (it reports why).

#![cfg(feature = "hub-postgres")]
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::sync::{Mutex, OnceLock};

use reyin_sync::codec::{DeviceRecord, Frame, Role};
use reyin_sync::crypto::{DeviceKeys, WorkspaceKey, seal_change_for_device, seal_snapshot};
use reyin_sync::hub::{Hub, HubConfig, HubStore};
use reyin_sync::ids::{DeviceId, ItemId, WorkspaceId};
use reyin_sync::postgres_store::PostgresStore;
use reyin_sync::store::StoredRecord;

fn url() -> Option<String> {
    std::env::var("REYIN_POSTGRES_URL").ok()
}

fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[test]
fn postgres_hub_parity() {
    let _guard = test_lock();
    let Some(url) = url() else {
        eprintln!("REYIN_POSTGRES_URL is not set; skipping Postgres parity test");
        return;
    };
    PostgresStore::reset(&url).unwrap();
    let root = DeviceKeys::random();
    let admin = DeviceKeys::random();
    let workspace = WorkspaceId::random();
    let admin_record = DeviceRecord {
        workspace,
        device: DeviceId::random(),
        ed25519: admin.ed25519_public(),
        x25519: admin.x25519_public(),
        role: Role::Admin,
        added_at: 1_730_000_000,
    };
    let store = PostgresStore::connect(&url).unwrap();
    store
        .put_roster_record(&StoredRecord {
            record: admin_record.clone(),
            signature: admin_record.sign(&root).unwrap(),
        })
        .unwrap();
    let now = Arc::new(Mutex::new(1_730_000_000i64));
    let clock_now = Arc::clone(&now);
    let hub = Hub::with_clock(
        store,
        HubConfig {
            workspace_id: workspace,
            root_ed25519: root.ed25519_public(),
            counter_block_max: 1000,
            lease_seconds: 60,
        },
        Arc::new(move || *clock_now.lock().unwrap()),
    )
    .unwrap();
    let nonce = [1u8; 32];
    let session = hub
        .authenticate(
            &nonce,
            &Frame::Hello {
                device: admin_record.device,
                ts: 1_730_000_000,
                sig: reyin_sync::crypto::sign_hello(&admin, &nonce, 1_730_000_000),
            },
        )
        .unwrap();

    let workspace_key = WorkspaceKey::random();
    let item = ItemId::random();
    for seq in 1..=2 {
        let change = seal_change_for_device(
            &admin,
            &workspace_key,
            workspace,
            item,
            seq,
            admin_record.device,
            b"payload",
        )
        .unwrap();
        hub.handle(
            &session,
            Frame::Push {
                item,
                seq,
                epoch: 1,
                ct: change.ciphertext,
                sig: change.signature,
            },
        )
        .unwrap();
    }
    let frames = hub.handle(&session, Frame::Pull { since: 1 }).unwrap();
    let Frame::Changes { items, cursor, .. } = &frames[0] else {
        panic!("expected changes");
    };
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].seq, 2);
    assert_eq!(*cursor, 2);

    let blob = [8u8; 32];
    hub.handle(
        &session,
        Frame::BlobPut {
            id: blob,
            part: 0,
            parts: 1,
            ct: vec![1, 2, 3],
        },
    )
    .unwrap();
    let frames = hub.handle(&session, Frame::BlobGet { id: blob }).unwrap();
    assert!(matches!(frames[0], Frame::BlobData { .. }));

    let counter = [9u8; 32];
    let frames = hub
        .handle(
            &session,
            Frame::CounterAlloc {
                key: counter,
                size: 100,
            },
        )
        .unwrap();
    assert!(matches!(frames[0], Frame::CounterBlock { start: 0, .. }));
    let frames = hub
        .handle(
            &session,
            Frame::CounterAlloc {
                key: counter,
                size: 100,
            },
        )
        .unwrap();
    assert!(matches!(frames[0], Frame::CounterBlock { start: 100, .. }));

    hub.handle(
        &session,
        Frame::DirAnnounce {
            printer_key: [7u8; 32],
            lease_s: 60,
            ct: vec![4],
        },
    )
    .unwrap();
    let frames = hub.handle(&session, Frame::DirList).unwrap();
    let Frame::DirEntries { entries } = &frames[0] else {
        panic!("expected directory");
    };
    assert_eq!(entries.len(), 1);
    *now.lock().unwrap() += 60;
    let frames = hub.handle(&session, Frame::DirList).unwrap();
    let Frame::DirEntries { entries } = &frames[0] else {
        panic!("expected directory");
    };
    assert!(entries.is_empty());

    // plaintext never reaches the hub rows
    let marker = b"PLAINTEXT-MARKER-abcdef";
    let plain = ItemId::random();
    let change = seal_change_for_device(
        &admin,
        &workspace_key,
        workspace,
        plain,
        1,
        admin_record.device,
        marker,
    )
    .unwrap();
    hub.handle(
        &session,
        Frame::Push {
            item: plain,
            seq: 1,
            epoch: 1,
            ct: change.ciphertext,
            sig: change.signature,
        },
    )
    .unwrap();
    let mut client = postgres::Client::connect(&url, postgres::NoTls).unwrap();
    let rows = client.query("SELECT ct FROM changes", &[]).unwrap();
    for row in rows {
        let ct: Vec<u8> = row.get(0);
        assert!(!ct.windows(marker.len()).any(|window| window == marker));
    }

    // roster survives a reconnect through the Postgres store
    drop(hub);
    let store = PostgresStore::connect(&url).unwrap();
    let hub = Hub::open(
        store,
        HubConfig {
            workspace_id: workspace,
            root_ed25519: root.ed25519_public(),
            counter_block_max: 1000,
            lease_seconds: 60,
        },
    )
    .unwrap();
    let session = hub
        .authenticate(
            &nonce,
            &Frame::Hello {
                device: admin_record.device,
                ts: 1_730_000_000,
                sig: reyin_sync::crypto::sign_hello(&admin, &nonce, 1_730_000_000),
            },
        )
        .unwrap();
    let frames = hub.handle(&session, Frame::Pull { since: 0 }).unwrap();
    let Frame::Changes { items, .. } = &frames[0] else {
        panic!("expected changes");
    };
    assert_eq!(items.len(), 3);

    // snapshot upload, retrieval and acknowledgement-gated compaction
    let snapshot_item = ItemId::random();
    let change = seal_change_for_device(
        &admin,
        &workspace_key,
        workspace,
        snapshot_item,
        1,
        admin_record.device,
        b"snapshot source",
    )
    .unwrap();
    hub.handle(
        &session,
        Frame::Push {
            item: snapshot_item,
            seq: 1,
            epoch: 1,
            ct: change.ciphertext,
            sig: change.signature,
        },
    )
    .unwrap();
    let latest = hub.handle(&session, Frame::Pull { since: 0 }).unwrap();
    let Frame::Changes { cursor, .. } = latest.last().unwrap() else {
        panic!("expected changes");
    };
    let sealed_snapshot = seal_snapshot(
        &admin,
        &workspace_key,
        workspace,
        snapshot_item,
        *cursor,
        b"snapshot body",
    )
    .unwrap();
    hub.handle(
        &session,
        Frame::SnapshotPut {
            item: snapshot_item,
            upto_cursor: *cursor,
            epoch: 1,
            ct: sealed_snapshot.ciphertext,
            sig: sealed_snapshot.signature,
        },
    )
    .unwrap();
    let frames = hub
        .handle(
            &session,
            Frame::SnapshotGet {
                item: snapshot_item,
            },
        )
        .unwrap();
    assert!(matches!(frames[0], Frame::SnapshotData { .. }));
    hub.handle(
        &session,
        Frame::SnapshotAck {
            item: snapshot_item,
            upto_cursor: *cursor,
        },
    )
    .unwrap();
    let frames = hub.handle(&session, Frame::Pull { since: 0 }).unwrap();
    let Frame::Changes { items, .. } = frames.last().unwrap() else {
        panic!("expected changes");
    };
    assert!(items.iter().all(|change| change.item != snapshot_item));
}

#[test]
fn postgres_migration_removes_legacy_snapshots() {
    let _guard = test_lock();
    let Ok(url) = std::env::var("REYIN_POSTGRES_URL") else {
        return;
    };
    let mut client = postgres::Client::connect(&url, postgres::NoTls).unwrap();
    client
        .batch_execute(
            "DROP TABLE IF EXISTS snapshots CASCADE;
             CREATE TABLE snapshots (
                 item TEXT PRIMARY KEY,
                 upto_cursor BIGINT NOT NULL,
                 epoch BIGINT NOT NULL,
                 ct BYTEA NOT NULL,
                 sig BYTEA NOT NULL
             );
             INSERT INTO snapshots VALUES ('legacy', 1, 1, ''::bytea, ''::bytea);",
        )
        .unwrap();
    let store = PostgresStore::connect(&url).unwrap();
    assert!(store.snapshot_headers().unwrap().is_empty());
}

#[test]
fn postgres_remove_meta_round_trips() {
    let _guard = test_lock();
    let Ok(url) = std::env::var("REYIN_POSTGRES_URL") else {
        return;
    };
    use reyin_sync::hub::HubStore;
    let store = PostgresStore::connect(&url).unwrap();
    store.set_meta("roundtrip", b"value").unwrap();
    assert_eq!(store.meta("roundtrip").unwrap(), Some(b"value".to_vec()));
    store.remove_meta("roundtrip").unwrap();
    assert!(store.meta("roundtrip").unwrap().is_none());
}
