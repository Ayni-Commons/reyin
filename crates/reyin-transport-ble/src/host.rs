//! Bridge to a host app (Flutter plugin on Android/iOS) that owns the platform BLE stack.
//!
//! The host implements [`HostBle`] and [`HostConnection`] in plain Rust (the FFI and Dart bindings
//! FFI layer forwards these calls to Kotlin/Swift and back). The transport core only ever
//! sees a [`BleBackend`], so host-linked builds share all chunking, pacing and buffering
//! logic with the `btleplug` desktop path.

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use futures_core::stream::BoxStream;
use reyin_model::transport::TransportError;
use uuid::Uuid;

use crate::backend::{
    BleBackend, BleConnection, DiscoveredPeripheral, GattService, WriteKind, clamp_payload,
};

/// Host-app scan/connect entry points.
#[async_trait]
pub trait HostBle: Send + Sync {
    /// Scan for peripherals for up to `timeout`; `service_filter` lists the known service
    /// UUIDs so hosts can pass them to their OS-level scan filter.
    async fn scan(
        &self,
        service_filter: &[Uuid],
        timeout: Duration,
    ) -> Result<Vec<DiscoveredPeripheral>, TransportError>;

    /// Connect to the peripheral with this platform id.
    async fn connect(&self, id: &str) -> Result<Arc<dyn HostConnection>, TransportError>;
}

/// Host-app handle to one connected peripheral.
#[async_trait]
pub trait HostConnection: Send + Sync {
    /// Discover the GATT service table.
    async fn discover(&self) -> Result<Vec<GattService>, TransportError>;

    /// Subscribe to notifications/indications on a characteristic.
    async fn subscribe(&self, characteristic: Uuid) -> Result<(), TransportError>;

    /// Unsubscribe from a characteristic.
    async fn unsubscribe(&self, characteristic: Uuid) -> Result<(), TransportError>;

    /// Negotiated ATT MTU. Hosts on Android map this to `onMtuChanged`; Apple platforms
    /// negotiate automatically and report the result.
    async fn mtu(&self, target: u16) -> Result<u16, TransportError>;

    /// Write one chunk; `kind` selects the ATT write command vs request.
    async fn write(
        &self,
        characteristic: Uuid,
        data: &[u8],
        kind: WriteKind,
    ) -> Result<(), TransportError>;

    /// Read a characteristic value (Device Information service).
    async fn read(&self, characteristic: Uuid) -> Result<Vec<u8>, TransportError>;

    /// Ask the host for a high-throughput connection while printing (Android maps this to
    /// `requestConnectionPriority(HIGH)`). Best effort: hosts that cannot change
    /// connection parameters return `Ok(())`.
    async fn request_high_priority(&self) -> Result<(), TransportError> {
        Ok(())
    }

    /// Notification/indication payloads, in arrival order.
    fn notifications(&self) -> BoxStream<'static, Vec<u8>>;

    /// Yields once when the link goes down.
    fn disconnect_events(&self) -> BoxStream<'static, ()>;

    /// Drop the connection.
    async fn disconnect(&self) -> Result<(), TransportError>;
}

/// A [`BleBackend`] that delegates to the host app.
pub struct HostBackend {
    host: Arc<dyn HostBle>,
}

impl HostBackend {
    /// Wrap the host implementation.
    pub fn new(host: Arc<dyn HostBle>) -> Self {
        Self { host }
    }
}

impl std::fmt::Debug for HostBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostBackend").finish_non_exhaustive()
    }
}

#[async_trait]
impl BleBackend for HostBackend {
    async fn scan(
        &self,
        service_filter: &[Uuid],
        timeout: Duration,
    ) -> Result<Vec<DiscoveredPeripheral>, TransportError> {
        self.host.scan(service_filter, timeout).await
    }

    async fn connect(&self, id: &str) -> Result<Arc<dyn BleConnection>, TransportError> {
        let connection = self.host.connect(id).await?;
        Ok(Arc::new(HostConnectionAdapter { connection }))
    }
}

struct HostConnectionAdapter {
    connection: Arc<dyn HostConnection>,
}

#[async_trait]
impl BleConnection for HostConnectionAdapter {
    async fn discover(&self) -> Result<Vec<GattService>, TransportError> {
        self.connection.discover().await
    }

    async fn subscribe(&self, _service: Uuid, characteristic: Uuid) -> Result<(), TransportError> {
        self.connection.subscribe(characteristic).await
    }

    async fn unsubscribe(
        &self,
        _service: Uuid,
        characteristic: Uuid,
    ) -> Result<(), TransportError> {
        self.connection.unsubscribe(characteristic).await
    }

    async fn mtu_payload(&self, target: u16) -> Result<usize, TransportError> {
        let mtu = self.connection.mtu(target).await?;
        Ok(clamp_payload(mtu))
    }

    async fn write(
        &self,
        _service: Uuid,
        characteristic: Uuid,
        data: &[u8],
        kind: WriteKind,
    ) -> Result<(), TransportError> {
        self.connection.write(characteristic, data, kind).await
    }

    async fn read_characteristic(
        &self,
        _service: Uuid,
        characteristic: Uuid,
    ) -> Result<Vec<u8>, TransportError> {
        self.connection.read(characteristic).await
    }

    async fn set_high_priority(&self) -> Result<(), TransportError> {
        self.connection.request_high_priority().await
    }

    fn notifications(&self) -> BoxStream<'static, Vec<u8>> {
        self.connection.notifications()
    }

    fn disconnect_events(&self) -> BoxStream<'static, ()> {
        self.connection.disconnect_events()
    }

    async fn disconnect(&self) -> Result<(), TransportError> {
        self.connection.disconnect().await
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::sync::Mutex as StdMutex;

    use super::*;
    use crate::backend::{GattCharacteristic, GattProperties, GattService};

    const SERVICE: Uuid = Uuid::from_u128(0x6e400001b5a3f393e0a9e50e24dcca9e);
    const WRITE: Uuid = Uuid::from_u128(0x6e400002b5a3f393e0a9e50e24dcca9e);
    const NOTIFY: Uuid = Uuid::from_u128(0x6e400003b5a3f393e0a9e50e24dcca9e);

    #[derive(Default)]
    struct HostState {
        scanned_with: Vec<Uuid>,
        writes: Vec<(Uuid, Vec<u8>, WriteKind)>,
        priority_requests: usize,
    }

    struct TestHost {
        state: Arc<StdMutex<HostState>>,
    }

    #[async_trait]
    impl HostBle for TestHost {
        async fn scan(
            &self,
            service_filter: &[Uuid],
            _timeout: Duration,
        ) -> Result<Vec<DiscoveredPeripheral>, TransportError> {
            self.state
                .lock()
                .unwrap()
                .scanned_with
                .extend_from_slice(service_filter);
            Ok(vec![DiscoveredPeripheral {
                id: "host-device".to_string(),
                name: Some("host printer".to_string()),
                rssi: Some(-42),
                services: vec![SERVICE],
            }])
        }

        async fn connect(&self, _id: &str) -> Result<Arc<dyn HostConnection>, TransportError> {
            Ok(Arc::new(TestHostConnection {
                state: Arc::clone(&self.state),
            }))
        }
    }

    struct TestHostConnection {
        state: Arc<StdMutex<HostState>>,
    }

    #[async_trait]
    impl HostConnection for TestHostConnection {
        async fn discover(&self) -> Result<Vec<GattService>, TransportError> {
            Ok(vec![GattService {
                uuid: SERVICE,
                characteristics: vec![
                    GattCharacteristic {
                        uuid: WRITE,
                        properties: GattProperties {
                            write: true,
                            write_without_response: true,
                            ..GattProperties::default()
                        },
                    },
                    GattCharacteristic {
                        uuid: NOTIFY,
                        properties: GattProperties {
                            notify: true,
                            ..GattProperties::default()
                        },
                    },
                ],
            }])
        }

        async fn subscribe(&self, _characteristic: Uuid) -> Result<(), TransportError> {
            Ok(())
        }

        async fn unsubscribe(&self, _characteristic: Uuid) -> Result<(), TransportError> {
            Ok(())
        }

        async fn mtu(&self, _target: u16) -> Result<u16, TransportError> {
            Ok(247)
        }

        async fn write(
            &self,
            characteristic: Uuid,
            data: &[u8],
            kind: WriteKind,
        ) -> Result<(), TransportError> {
            self.state
                .lock()
                .unwrap()
                .writes
                .push((characteristic, data.to_vec(), kind));
            Ok(())
        }

        async fn read(&self, _characteristic: Uuid) -> Result<Vec<u8>, TransportError> {
            Err(TransportError::Unsupported)
        }

        async fn request_high_priority(&self) -> Result<(), TransportError> {
            self.state.lock().unwrap().priority_requests += 1;
            Ok(())
        }

        fn notifications(&self) -> BoxStream<'static, Vec<u8>> {
            Box::pin(futures_util::stream::pending())
        }

        fn disconnect_events(&self) -> BoxStream<'static, ()> {
            Box::pin(futures_util::stream::pending())
        }

        async fn disconnect(&self) -> Result<(), TransportError> {
            Ok(())
        }
    }

    #[tokio::test]
    async fn host_backend_flows_through_ble_backend() {
        let state = Arc::new(StdMutex::new(HostState::default()));
        let backend = HostBackend::new(Arc::new(TestHost {
            state: Arc::clone(&state),
        }));

        let filter = crate::services::known_service_uuids();
        let found = backend.scan(&filter, Duration::from_secs(1)).await.unwrap();
        assert_eq!(found[0].id, "host-device");
        assert_eq!(found[0].rssi, Some(-42));
        assert!(!state.lock().unwrap().scanned_with.is_empty());

        let connection = backend.connect("host-device").await.unwrap();
        assert_eq!(connection.mtu_payload(185).await.unwrap(), 244);
        connection
            .write(SERVICE, WRITE, b"chunk", WriteKind::WithResponse)
            .await
            .unwrap();
        assert_eq!(
            state.lock().unwrap().writes,
            [(WRITE, b"chunk".to_vec(), WriteKind::WithResponse)]
        );
    }

    #[tokio::test]
    async fn host_connection_adapter_forwards_control_calls() {
        let state = Arc::new(StdMutex::new(HostState::default()));
        let backend = HostBackend::new(Arc::new(TestHost {
            state: Arc::clone(&state),
        }));
        let connection = backend.connect("host-device").await.unwrap();

        connection.unsubscribe(SERVICE, NOTIFY).await.unwrap();
        assert!(matches!(
            connection.read_characteristic(SERVICE, NOTIFY).await,
            Err(TransportError::Unsupported)
        ));
        connection.set_high_priority().await.unwrap();
        assert_eq!(state.lock().unwrap().priority_requests, 1);
        // The stream adapters forward the host streams unchanged.
        let _ = connection.notifications();
        let _ = connection.disconnect_events();
        connection.disconnect().await.unwrap();
    }
}
