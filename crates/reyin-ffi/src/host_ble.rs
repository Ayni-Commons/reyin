//! HostBle/HostConnection adapter over the FFI host bridge.
use crate::{
    budget::Budget,
    host_bridge::{Bridge, PendingFuture},
    host_codec, host_connections,
};
use async_trait::async_trait;
use futures_core::stream::BoxStream;
use reyin_model::{
    Error, ErrorCode,
    transport::{PermissionKind, TransportError},
};
use reyin_transport_ble::{
    DiscoveredPeripheral, GattCharacteristic, GattProperties, GattService, HostBle, HostConnection,
    WriteKind,
};
use std::{
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll},
    time::Duration,
};
use uuid::Uuid;

fn mapped(error: Error) -> TransportError {
    match error.code {
        ErrorCode::ETransportTimeout => TransportError::Timeout,
        ErrorCode::ETransportGone => TransportError::Gone,
        ErrorCode::ETransportBusy => TransportError::Busy("host busy".into()),
        ErrorCode::EPermissionRequired => TransportError::Permission(PermissionKind::Bluetooth),
        _ => TransportError::Io(std::io::Error::other("host request rejected")),
    }
}
fn rejected() -> TransportError {
    TransportError::Io(std::io::Error::other("invalid FFI host reply"))
}

async fn finish<T>(
    future: PendingFuture,
    bridge: &Bridge,
    parse: impl FnOnce(&[u8], &Budget) -> Result<T, Error>,
) -> Result<T, TransportError> {
    let reply = future.await?;
    let budget = bridge.budget();
    let value = parse(reply.bytes(), &budget).map_err(|_| rejected())?;
    reply.acknowledge();
    Ok(value)
}

struct Empty;
impl futures_core::Stream for Empty {
    type Item = Vec<u8>;
    fn poll_next(self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<Option<Vec<u8>>> {
        Poll::Ready(None)
    }
}
struct EmptyUnit;
impl futures_core::Stream for EmptyUnit {
    type Item = ();
    fn poll_next(self: Pin<&mut Self>, _context: &mut Context<'_>) -> Poll<Option<()>> {
        Poll::Ready(None)
    }
}

pub(crate) struct Adapter {
    bridge: Arc<Bridge>,
}
impl Adapter {
    pub(crate) fn new(bridge: Arc<Bridge>) -> Self {
        Self { bridge }
    }
}
#[async_trait]
impl HostBle for Adapter {
    async fn scan(
        &self,
        service_filter: &[Uuid],
        timeout: Duration,
    ) -> Result<Vec<DiscoveredPeripheral>, TransportError> {
        let millis = u64::try_from(timeout.as_millis())
            .unwrap_or(30_000)
            .clamp(1, 30_000);
        let future = self.bridge.scan(service_filter, millis).map_err(mapped)?;
        let items = finish(future, &self.bridge, host_codec::parse_scan).await?;
        Ok(items
            .value
            .into_iter()
            .map(|item| DiscoveredPeripheral {
                id: item.id,
                name: item.name,
                rssi: item.rssi,
                services: item.services,
            })
            .collect())
    }

    async fn connect(&self, id: &str) -> Result<Arc<dyn HostConnection>, TransportError> {
        let (connection, future) = self.bridge.connect(id).map_err(mapped)?;
        let reply = future.await?;
        host_codec::parse_empty(reply.bytes(), &self.bridge.budget()).map_err(|_| rejected())?;
        self.bridge.promote(connection, id).map_err(mapped)?;
        reply.acknowledge();
        let (notifications, disconnects) = match self.bridge.streams(connection) {
            Ok((notifications, disconnects)) => (Some(notifications), Some(disconnects)),
            Err(_) => (None, None),
        };
        Ok(Arc::new(Connection {
            bridge: self.bridge.clone(),
            connection,
            notifications: Mutex::new(notifications),
            disconnects: Mutex::new(disconnects),
        }))
    }
}

struct Connection {
    bridge: Arc<Bridge>,
    connection: u64,
    notifications: Mutex<Option<host_connections::NotificationStream>>,
    disconnects: Mutex<Option<host_connections::DisconnectStream>>,
}
impl Connection {
    async fn empty(&self, made: Result<PendingFuture, Error>) -> Result<(), TransportError> {
        let future = made.map_err(mapped)?;
        finish(future, &self.bridge, host_codec::parse_empty).await
    }
}
#[async_trait]
impl HostConnection for Connection {
    async fn discover(&self) -> Result<Vec<GattService>, TransportError> {
        let future = self.bridge.discover(self.connection).map_err(mapped)?;
        let services = finish(future, &self.bridge, host_codec::parse_discover).await?;
        Ok(services
            .value
            .into_iter()
            .map(|service| GattService {
                uuid: service.uuid,
                characteristics: service
                    .characteristics
                    .into_iter()
                    .map(|characteristic| GattCharacteristic {
                        uuid: characteristic.uuid,
                        properties: GattProperties {
                            read: characteristic.read,
                            write: characteristic.write,
                            write_without_response: characteristic.write_without_response,
                            notify: characteristic.notify,
                            indicate: characteristic.indicate,
                        },
                    })
                    .collect(),
            })
            .collect())
    }

    async fn subscribe(&self, characteristic: Uuid) -> Result<(), TransportError> {
        let made = self.bridge.subscribe(self.connection, characteristic);
        self.empty(made).await
    }

    async fn unsubscribe(&self, characteristic: Uuid) -> Result<(), TransportError> {
        let made = self.bridge.unsubscribe(self.connection, characteristic);
        self.empty(made).await
    }

    async fn mtu(&self, target: u16) -> Result<u16, TransportError> {
        let future = self.bridge.mtu(self.connection, target).map_err(mapped)?;
        finish(future, &self.bridge, host_codec::parse_mtu)
            .await
            .map(|parsed| parsed.value)
    }

    async fn write(
        &self,
        characteristic: Uuid,
        data: &[u8],
        kind: WriteKind,
    ) -> Result<(), TransportError> {
        let made = self.bridge.write(
            self.connection,
            characteristic,
            data,
            kind == WriteKind::WithResponse,
        );
        self.empty(made).await
    }

    async fn read(&self, characteristic: Uuid) -> Result<Vec<u8>, TransportError> {
        let future = self
            .bridge
            .read(self.connection, characteristic)
            .map_err(mapped)?;
        finish(future, &self.bridge, host_codec::parse_read)
            .await
            .map(|parsed| parsed.value)
    }

    async fn request_high_priority(&self) -> Result<(), TransportError> {
        let made = self.bridge.high_priority(self.connection);
        self.empty(made).await
    }

    fn notifications(&self) -> BoxStream<'static, Vec<u8>> {
        match self
            .notifications
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            Some(stream) => Box::pin(stream),
            None => Box::pin(Empty),
        }
    }

    fn disconnect_events(&self) -> BoxStream<'static, ()> {
        match self
            .disconnects
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            Some(stream) => Box::pin(stream),
            None => Box::pin(EmptyUnit),
        }
    }

    async fn disconnect(&self) -> Result<(), TransportError> {
        // Even a cancelled disconnect future releases the generation slot; the
        // native teardown itself may then be owed to the host's own disposal.
        let _removal = Removal {
            bridge: self.bridge.clone(),
            connection: self.connection,
        };
        let future = self
            .bridge
            .disconnect(self.connection)
            .await
            .map_err(mapped)?;
        finish(future, &self.bridge, host_codec::parse_empty).await
    }
}
struct Removal {
    bridge: Arc<Bridge>,
    connection: u64,
}
impl Drop for Removal {
    fn drop(&mut self) {
        self.bridge.forget_connection(self.connection);
    }
}
impl Drop for Connection {
    fn drop(&mut self) {
        // A connection dropped without a successful disconnect must not keep a
        // slot or deliver notifications for a generation the core abandoned.
        self.bridge.forget_connection(self.connection);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, unsafe_code)]
    use super::*;
    use crate::{
        budget::Counter,
        host_bridge::{HostUserdata, Received, Vtable},
    };
    use std::{
        ffi::{c_char, c_void},
        sync::Weak,
        time::Duration,
    };

    struct Host {
        bridge: Weak<Bridge>,
    }
    extern "C" fn dispatch(host: *mut c_void, id: u64, json: *const c_char, len: usize) {
        // SAFETY: the test keeps the Host alive for the dispatch.
        let host = unsafe { &*(host as *const Host) };
        if id == 0 {
            return;
        }
        let bytes = unsafe { std::slice::from_raw_parts(json.cast::<u8>(), len) };
        let value: serde_json::Value = serde_json::from_slice(bytes).unwrap();
        let reply: &[u8] = match value["op"].as_str().unwrap() {
            "scan" => {
                br#"[{"id":"aa","name":"QL","services":["6e400001-b5a3-f393-e0a9-e50e24dcca9e"]}]"#
            }
            "mtu" => br#"{"mtu":247}"#,
            "discover" => br#"[]"#,
            "read" => br#"{"data":[1,2]}"#,
            _ => br#"{}"#,
        };
        let bridge = host.bridge.upgrade().unwrap();
        let received = Received::admit(reply, &bridge.budget()).unwrap();
        bridge.complete(id, 0, Some(received)).unwrap();
    }

    #[tokio::test]
    async fn adapter_scan_connect_mtu_and_disconnect_roundtrip() {
        let bridge = Bridge::new(Budget::new(Counter::new(1 << 24), 1 << 24));
        let host = Arc::new(Host {
            bridge: Arc::downgrade(&bridge),
        });
        bridge
            .register(Vtable {
                request: dispatch,
                host: HostUserdata::new(Arc::as_ptr(&host) as *mut c_void),
            })
            .unwrap();
        struct Finish(Arc<Bridge>);
        impl Drop for Finish {
            fn drop(&mut self) {
                self.0.finish_close();
            }
        }
        let _finish = Finish(bridge.clone());
        let adapter = Adapter::new(bridge.clone());
        let devices = adapter.scan(&[], Duration::from_millis(100)).await.unwrap();
        assert_eq!(devices.len(), 1);
        assert_eq!(devices[0].id, "aa");
        let connection = adapter.connect("aa").await.unwrap();
        assert_eq!(connection.mtu(100).await.unwrap(), 247);
        assert_eq!(connection.read(Uuid::nil()).await.unwrap(), vec![1, 2]);
        connection.disconnect().await.unwrap();
        bridge.finish_close();
        drop(host);
    }
}
