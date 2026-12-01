//! The app key-store bridge: Keychain (Apple), Keystore (Android), DPAPI (Windows)
//! and Secret Service (Linux) live in Dart; Rust asks for the workspace secrets
//! through the same bounded request/reply channel as the host backends.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use reyin_sync::SyncError;
use reyin_sync::client::KeyStore;

use crate::bridge::{CALLBACK_KEYSTORE_REQUEST, RequestBridge};
use crate::wire;

const KEYSTORE_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_NAME_BYTES: usize = 256;
const MAX_SECRET_BYTES: usize = 4096;

/// A \`reyin-sync\` key store implemented by the Dart app.
pub struct DartKeyStore {
    bridge: Arc<RequestBridge>,
}

impl DartKeyStore {
    /// Wrap the shared request bridge.
    pub fn new(bridge: Arc<RequestBridge>) -> Self {
        Self { bridge }
    }

    fn call(&self, payload: Value) -> Result<Value, SyncError> {
        self.bridge
            .request_sync(CALLBACK_KEYSTORE_REQUEST, payload, KEYSTORE_TIMEOUT)
            .map_err(|_| SyncError::Store("app key store did not answer".to_string()))
    }
}

fn check_name(name: &str) -> Result<(), SyncError> {
    if name.is_empty() || name.len() > MAX_NAME_BYTES || name.contains('\0') {
        return Err(SyncError::InvalidData(
            "key store name is out of bounds".to_string(),
        ));
    }
    Ok(())
}

impl KeyStore for DartKeyStore {
    fn load(&self, name: &str) -> Result<Option<Vec<u8>>, SyncError> {
        check_name(name)?;
        let reply = self.call(json!({"op": "load", "name": name}))?;
        match reply.get("secret") {
            Some(Value::Null) | None => Ok(None),
            Some(Value::String(text)) => {
                if text.len() > MAX_SECRET_BYTES * 2 + 4 {
                    return Err(SyncError::Store("key store reply is too large".to_string()));
                }
                wire::b64_decode(text, "key store secret")
                    .map(Some)
                    .map_err(|_| {
                        SyncError::Store("key store returned an invalid secret".to_string())
                    })
            }
            Some(_) => Err(SyncError::Store(
                "key store returned an invalid reply".to_string(),
            )),
        }
    }

    fn store(&self, name: &str, secret: &[u8]) -> Result<(), SyncError> {
        check_name(name)?;
        if secret.len() > MAX_SECRET_BYTES {
            return Err(SyncError::Store(
                "secret exceeds the key store limit".to_string(),
            ));
        }
        self.call(json!({
            "op": "store",
            "name": name,
            "secret": wire::b64_encode(secret),
        }))
        .map(|_| ())
    }

    fn delete(&self, name: &str) -> Result<(), SyncError> {
        check_name(name)?;
        self.call(json!({"op": "delete", "name": name})).map(|_| ())
    }
}
