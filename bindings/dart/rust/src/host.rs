//! The mobile host backends: BLE over a Dart/native bridge, DNS-SD registration
//! and the Android file-descriptor registration hooks.
//!
//! The native plugin (Kotlin on Android, Swift on iOS/macOS) owns the platform
//! stacks. Rust sends bounded JSON requests to Dart, which forwards them to the
//! platform channel; operations complete through \`reyin_dart_ble_complete\` (used for
//! BLE and DNS-SD replies alike). Refusals never carry native diagnostics: only the
//! fixed timeout/gone/busy/permission/internal categories cross back.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures_core::stream::BoxStream;
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::sync::broadcast;
use tokio_stream::wrappers::BroadcastStream;
use uuid::Uuid;

use reyin_model::transport::TransportError;
use reyin_transport_ble::{
    DiscoveredPeripheral, GattCharacteristic, GattProperties, GattService, HostBle, HostConnection,
    WriteKind,
};

use crate::bridge::{CALLBACK_HOST_REQUEST, CALLBACK_NSD_REQUEST, RequestBridge};
use crate::wire;

/// Maximum services/characteristics accepted in one discovery reply.
const MAX_GATT_ITEMS: usize = 256;
/// Maximum peripherals accepted in one scan reply.
const MAX_SCAN_ITEMS: usize = 256;

struct ConnectionEntry {
    notify: broadcast::Sender<Vec<u8>>,
    down: broadcast::Sender<()>,
}

/// Registry of live BLE connections, shared by the backend, connections and the
/// injection entry points.
#[derive(Default)]
pub struct ConnectionRegistry {
    next: AtomicU64,
    entries: Mutex<HashMap<u64, ConnectionEntry>>,
}

impl ConnectionRegistry {
    fn open(&self) -> (u64, broadcast::Sender<Vec<u8>>, broadcast::Sender<()>) {
        let id = self.next.fetch_add(1, Ordering::SeqCst).max(1);
        let (notify, _) = broadcast::channel(1024);
        let (down, _) = broadcast::channel(8);
        let entry = ConnectionEntry {
            notify: notify.clone(),
            down: down.clone(),
        };
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id, entry);
        (id, notify, down)
    }

    fn remove(&self, id: u64) -> Option<ConnectionEntry> {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&id)
    }

    /// Inject one notification packet.
    pub fn notify(&self, id: u64, data: &[u8]) -> Result<(), TransportError> {
        let entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(entry) = entries.get(&id) else {
            return Err(TransportError::Gone);
        };
        entry
            .notify
            .send(data.to_vec())
            .map(|_| ())
            .map_err(|_| TransportError::Gone)
    }

    /// Inject the link-down event for a connection generation.
    pub fn disconnect(&self, id: u64) -> Result<(), TransportError> {
        let Some(entry) = self.remove(id) else {
            return Err(TransportError::Gone);
        };
        let _ = entry.down.send(());
        Ok(())
    }

    fn count(&self) -> usize {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

/// Host BLE backend that forwards every operation to Dart.
pub struct DartHostBle {
    bridge: Arc<RequestBridge>,
    connections: Arc<ConnectionRegistry>,
}

impl DartHostBle {
    /// Wrap the request bridge.
    pub fn new(bridge: Arc<RequestBridge>) -> Self {
        Self {
            bridge,
            connections: Arc::new(ConnectionRegistry::default()),
        }
    }

    /// The connection registry used by the injection entry points.
    pub fn connections(&self) -> Arc<ConnectionRegistry> {
        Arc::clone(&self.connections)
    }
}

fn uuid_list(value: Option<&Value>, what: &str) -> Result<Vec<Uuid>, TransportError> {
    let Some(items) = value.and_then(Value::as_array) else {
        return Err(TransportError::Unsupported);
    };
    if items.len() > MAX_SCAN_ITEMS {
        return Err(TransportError::Unsupported);
    }
    items
        .iter()
        .map(|item| {
            item.as_str()
                .and_then(|text| Uuid::parse_str(text).ok())
                .ok_or_else(|| {
                    tracing::debug!(field = what, "host returned an invalid UUID");
                    TransportError::Unsupported
                })
        })
        .collect()
}

#[async_trait::async_trait]
impl HostBle for DartHostBle {
    async fn scan(
        &self,
        service_filter: &[Uuid],
        timeout: Duration,
    ) -> Result<Vec<DiscoveredPeripheral>, TransportError> {
        let services: Vec<String> = service_filter.iter().map(ToString::to_string).collect();
        let timeout_ms = u64::try_from(timeout.as_millis())
            .unwrap_or(u64::MAX)
            .min(30_000);
        let reply = self
            .bridge
            .request(
                CALLBACK_HOST_REQUEST,
                json!({"op": "scan", "services": services, "timeoutMs": timeout_ms}),
            )
            .await?;
        let Some(items) = reply.as_array() else {
            return Err(TransportError::Unsupported);
        };
        if items.len() > MAX_SCAN_ITEMS {
            return Err(TransportError::Unsupported);
        }
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            let Some(id) = item.get("id").and_then(Value::as_str) else {
                return Err(TransportError::Unsupported);
            };
            let name = item
                .get("name")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let rssi = item
                .get("rssi")
                .and_then(Value::as_i64)
                .and_then(|value| i16::try_from(value).ok());
            let services = uuid_list(item.get("services"), "scan.services")?;
            out.push(DiscoveredPeripheral {
                id: id.to_string(),
                name,
                rssi,
                services,
            });
        }
        Ok(out)
    }

    async fn connect(&self, id: &str) -> Result<Arc<dyn HostConnection>, TransportError> {
        if self.connections.count() >= 64 {
            return Err(TransportError::Busy(
                "too many live host BLE connections".to_string(),
            ));
        }
        let (connection, notify, down) = self.connections.open();
        let reply = self
            .bridge
            .request(
                CALLBACK_HOST_REQUEST,
                json!({"op": "connect", "deviceId": id, "connection": connection}),
            )
            .await;
        if let Err(error) = reply {
            let _ = self.connections.remove(connection);
            return Err(error);
        }
        Ok(Arc::new(DartConnection {
            bridge: Arc::clone(&self.bridge),
            connections: Arc::clone(&self.connections),
            connection,
            notify,
            down,
        }))
    }
}

/// One connected peripheral over the host backend.
pub struct DartConnection {
    bridge: Arc<RequestBridge>,
    connections: Arc<ConnectionRegistry>,
    connection: u64,
    notify: broadcast::Sender<Vec<u8>>,
    down: broadcast::Sender<()>,
}

impl DartConnection {
    async fn call(&self, op: &str, extra: Value) -> Result<Value, TransportError> {
        let mut payload = match extra {
            Value::Object(map) => map,
            _ => return Err(TransportError::Unsupported),
        };
        payload.insert("op".to_string(), Value::String(op.to_string()));
        payload.insert("connection".to_string(), json!(self.connection));
        self.bridge
            .request(CALLBACK_HOST_REQUEST, Value::Object(payload))
            .await
    }
}

#[async_trait::async_trait]
impl HostConnection for DartConnection {
    async fn discover(&self) -> Result<Vec<GattService>, TransportError> {
        let reply = self.call("discover", json!({})).await?;
        let Some(items) = reply.as_array() else {
            return Err(TransportError::Unsupported);
        };
        if items.len() > MAX_GATT_ITEMS {
            return Err(TransportError::Unsupported);
        }
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            let uuid = item
                .get("uuid")
                .and_then(Value::as_str)
                .and_then(|text| Uuid::parse_str(text).ok())
                .ok_or(TransportError::Unsupported)?;
            let Some(characteristics) = item.get("characteristics").and_then(Value::as_array)
            else {
                return Err(TransportError::Unsupported);
            };
            if characteristics.len() > MAX_GATT_ITEMS {
                return Err(TransportError::Unsupported);
            }
            let mut parsed = Vec::with_capacity(characteristics.len());
            for characteristic in characteristics {
                let uuid = characteristic
                    .get("uuid")
                    .and_then(Value::as_str)
                    .and_then(|text| Uuid::parse_str(text).ok())
                    .ok_or(TransportError::Unsupported)?;
                let flag = |name: &str| {
                    characteristic
                        .get(name)
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                };
                parsed.push(GattCharacteristic {
                    uuid,
                    properties: GattProperties {
                        read: flag("read"),
                        write: flag("write"),
                        write_without_response: flag("writeWithoutResponse"),
                        notify: flag("notify"),
                        indicate: flag("indicate"),
                    },
                });
            }
            out.push(GattService {
                uuid,
                characteristics: parsed,
            });
        }
        Ok(out)
    }

    async fn subscribe(&self, characteristic: Uuid) -> Result<(), TransportError> {
        self.call(
            "subscribe",
            json!({"characteristic": characteristic.to_string()}),
        )
        .await
        .map(|_| ())
    }

    async fn unsubscribe(&self, characteristic: Uuid) -> Result<(), TransportError> {
        self.call(
            "unsubscribe",
            json!({"characteristic": characteristic.to_string()}),
        )
        .await
        .map(|_| ())
    }

    async fn mtu(&self, target: u16) -> Result<u16, TransportError> {
        let reply = self.call("mtu", json!({"target": target})).await?;
        reply
            .get("mtu")
            .and_then(Value::as_u64)
            .and_then(|value| u16::try_from(value).ok())
            .filter(|value| *value >= 23)
            .ok_or(TransportError::Unsupported)
    }

    async fn write(
        &self,
        characteristic: Uuid,
        data: &[u8],
        kind: WriteKind,
    ) -> Result<(), TransportError> {
        if data.len() > 64 * 1024 {
            return Err(TransportError::Busy(
                "BLE write chunk too large".to_string(),
            ));
        }
        self.call(
            "write",
            json!({
                "characteristic": characteristic.to_string(),
                "data": wire::b64_encode(data),
                "withResponse": matches!(kind, WriteKind::WithResponse),
            }),
        )
        .await
        .map(|_| ())
    }

    async fn read(&self, characteristic: Uuid) -> Result<Vec<u8>, TransportError> {
        let reply = self
            .call(
                "read",
                json!({"characteristic": characteristic.to_string()}),
            )
            .await?;
        let encoded = reply
            .get("data")
            .and_then(Value::as_str)
            .ok_or(TransportError::Unsupported)?;
        wire::b64_decode(encoded, "BLE read reply").map_err(|_| TransportError::Unsupported)
    }

    async fn request_high_priority(&self) -> Result<(), TransportError> {
        self.call("highPriority", json!({})).await.map(|_| ())
    }

    fn notifications(&self) -> BoxStream<'static, Vec<u8>> {
        BroadcastStream::new(self.notify.subscribe())
            .filter_map(|item| async move { item.ok() })
            .boxed()
    }

    fn disconnect_events(&self) -> BoxStream<'static, ()> {
        BroadcastStream::new(self.down.subscribe())
            .filter_map(|item| async move { item.ok().map(|_| ()) })
            .boxed()
    }

    async fn disconnect(&self) -> Result<(), TransportError> {
        let reply = self.call("disconnect", json!({})).await;
        let _ = self.connections.remove(self.connection);
        let _ = self.down.send(());
        reply.map(|_| ())
    }
}

/// Host DNS-SD registrar forwarded to the native NSD / NetService implementation.
pub struct DartNsdRegistrar {
    bridge: Arc<RequestBridge>,
    next: AtomicU64,
}

impl DartNsdRegistrar {
    /// Wrap the request bridge.
    pub fn new(bridge: Arc<RequestBridge>) -> Self {
        Self {
            bridge,
            next: AtomicU64::new(1),
        }
    }

    async fn call(&self, payload: Value) -> Result<Value, reyin_ipp::server::IppServerError> {
        self.bridge
            .request(CALLBACK_NSD_REQUEST, payload)
            .await
            .map_err(|_| reyin_ipp::server::IppServerError::DnsSd)
    }
}

#[async_trait::async_trait]
impl reyin_ipp::server::DnsSdRegistrar for DartNsdRegistrar {
    async fn register(
        &self,
        record: reyin_ipp::dnssd::ServiceRecord,
    ) -> Result<reyin_ipp::server::RegistrationId, reyin_ipp::server::IppServerError> {
        let registration = self.next.fetch_add(1, Ordering::SeqCst).max(1);
        self.call(json!({
            "op": "nsd.register",
            "registrationId": registration,
            "instance": record.instance,
            "serviceType": record.service_type,
            "subtypes": record.subtypes,
            "port": record.port,
            "txt": record.txt,
        }))
        .await?;
        Ok(reyin_ipp::server::RegistrationId(registration))
    }

    async fn update_txt(
        &self,
        id: reyin_ipp::server::RegistrationId,
        txt: Vec<(String, String)>,
    ) -> Result<(), reyin_ipp::server::IppServerError> {
        self.call(json!({
            "op": "nsd.update",
            "registrationId": id.0,
            "txt": txt,
        }))
        .await
        .map(|_| ())
    }

    async fn unregister(
        &self,
        id: reyin_ipp::server::RegistrationId,
    ) -> Result<(), reyin_ipp::server::IppServerError> {
        self.call(json!({
            "op": "nsd.unregister",
            "registrationId": id.0,
        }))
        .await
        .map(|_| ())
    }
}

/// Parse the address text the native plugin sends with a descriptor: a JSON
/// `DeviceAddress` (`{"kind":"usb","address":"usb:0a5f:0181:SN"}`). Plain text is
/// refused, so a plugin that sends it fails loudly instead of registering nothing.
#[cfg(any(target_os = "android", test))]
fn parse_device_address(
    text: &str,
) -> Result<reyin_model::transport::DeviceAddress, TransportError> {
    serde_json::from_str(text).map_err(|_| TransportError::Unsupported)
}

/// Parse and register one Android USB file descriptor for a stable address.
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
pub fn register_usb_fd(
    provider: &reyin_transport_usb::UsbProvider,
    fd: i32,
    address: &str,
) -> Result<(), TransportError> {
    use std::os::fd::FromRawFd as _;
    if fd < 0 {
        return Err(TransportError::Unsupported);
    }
    let address = parse_device_address(address)?;
    // SAFETY: the native plugin detached this descriptor from its
    // ParcelFileDescriptor (detachFd) and transfers ownership to Rust; it is not
    // used or closed anywhere else after this call.
    let owned = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) };
    provider.register_android_fd(owned, address)
}

/// Parse and register one Android Bluetooth Classic (SPP) file descriptor.
#[cfg(target_os = "android")]
#[allow(unsafe_code)]
pub fn register_spp_fd(
    provider: &reyin_transport_bt_classic::BtClassicProvider,
    fd: i32,
    address: &str,
) -> Result<(), TransportError> {
    use std::os::fd::FromRawFd as _;
    if fd < 0 {
        return Err(TransportError::Unsupported);
    }
    let address = parse_device_address(address)?;
    // SAFETY: the native plugin detached this descriptor from its
    // BluetoothSocket (ParcelFileDescriptor.detachFd) and transfers ownership to
    // Rust; it is not used or closed anywhere else after this call.
    let owned = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd) };
    provider.register_android_fd(owned, address)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use reyin_model::transport::TransportKind;

    use super::*;

    #[test]
    fn parses_the_address_text_the_android_plugin_sends() {
        // The same text the plugin's unit test expects from its address builder.
        let parsed = parse_device_address(r#"{"kind":"usb","address":"usb:0a5f:0181:SN%3A1"}"#);
        let parsed = parsed.unwrap();
        assert_eq!(parsed.kind, TransportKind::Usb);
        assert_eq!(parsed.address, "usb:0a5f:0181:SN%3A1");
    }

    #[test]
    fn parses_the_classic_address_text_the_android_plugin_sends() {
        // The same text the plugin's unit test expects from its address builder.
        let parsed =
            parse_device_address(r#"{"kind":"bt-classic","address":"bt:AA:BB:CC:DD:EE:FF"}"#);
        let parsed = parsed.unwrap();
        assert_eq!(parsed.kind, TransportKind::BtClassic);
        assert_eq!(parsed.address, "bt:AA:BB:CC:DD:EE:FF");
    }

    #[test]
    fn refuses_plain_address_text() {
        for text in ["usb:0a5f:0181:SN", "bt:AA:BB:CC:DD:EE:FF", "", "{}"] {
            assert!(matches!(
                parse_device_address(text),
                Err(TransportError::Unsupported)
            ));
        }
    }
}
