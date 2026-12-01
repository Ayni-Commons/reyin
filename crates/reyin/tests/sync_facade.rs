//! The `sync` facade feature exposes the reyin-sync client.

#![cfg(feature = "sync")]
#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use reyin::sync::client::{KeyStore, MemoryKeyStore, SyncClient};
use reyin::sync::items::PrinterSettings;
use reyin::sync::store::Store;

#[test]
fn facade_creates_and_reopens_a_workspace() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("sync.db");
    let keystore: Arc<dyn KeyStore> = Arc::new(MemoryKeyStore::new());
    let (id, info) = {
        let mut client =
            SyncClient::create_workspace(Store::open(&path).unwrap(), Arc::clone(&keystore), "app")
                .unwrap();
        let id = reyin::sync::ids::ItemId::random();
        client
            .put(
                id,
                &PrinterSettings {
                    printer: "sim".to_string(),
                    shared: true,
                    ..PrinterSettings::default()
                },
            )
            .unwrap();
        (id, client.workspace_info())
    };
    let mut client = SyncClient::open(Store::open(&path).unwrap(), keystore).unwrap();
    assert_eq!(client.workspace_info(), info);
    let settings: PrinterSettings = client.get(id).unwrap();
    assert!(settings.shared);
    assert_eq!(client.items(None).len(), 1);
}
