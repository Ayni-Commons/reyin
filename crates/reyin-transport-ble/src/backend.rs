//! Backend abstraction: the transport core talks to GATT through [`BleBackend`] and
//! [`BleConnection`] so the same chunking, pacing and buffering logic runs on `btleplug`
//! (desktop), a host-app bridge (mobile), and the mock used by tests.

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use futures_core::stream::BoxStream;
use reyin_model::transport::TransportError;
use uuid::Uuid;

/// How a chunk is written to a GATT characteristic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteKind {
    /// ATT write request; the peripheral confirms each chunk (flow control by acks).
    WithResponse,
    /// ATT write command; unacknowledged, so the implementation paces chunks itself.
    WithoutResponse,
}

/// A printer (or candidate) seen while scanning.
#[derive(Clone, Debug, PartialEq)]
pub struct DiscoveredPeripheral {
    /// Platform address: MAC on Linux/Windows, per-app UUID on Apple platforms.
    pub id: String,
    /// Advertised (or local) name, when known.
    pub name: Option<String>,
    /// Received signal strength in dBm, when known.
    pub rssi: Option<i16>,
    /// Advertised service UUIDs.
    pub services: Vec<Uuid>,
}

/// Properties of a GATT characteristic relevant to the transport.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GattProperties {
    /// Supports ATT read.
    pub read: bool,
    /// Supports ATT write (with response).
    pub write: bool,
    /// ATT write without response.
    pub write_without_response: bool,
    /// Notifications.
    pub notify: bool,
    /// Indications.
    pub indicate: bool,
}

/// A GATT characteristic with the properties the transport cares about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GattCharacteristic {
    /// Characteristic UUID.
    pub uuid: Uuid,
    /// Supported properties.
    pub properties: GattProperties,
}

/// A GATT service and its characteristics, as discovered on the connected device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GattService {
    /// Service UUID.
    pub uuid: Uuid,
    /// Characteristics of this service.
    pub characteristics: Vec<GattCharacteristic>,
}

/// Arrival or removal of a scanned peripheral, before provider-level filtering.
#[derive(Clone, Debug, PartialEq)]
pub enum PeripheralEvent {
    /// A peripheral appeared (or updated while unseen).
    Appeared(DiscoveredPeripheral),
    /// A previously appeared peripheral disappeared; carries the platform id.
    Disappeared(String),
}

/// Discovers and connects BLE peripherals.
#[async_trait]
pub trait BleBackend: Send + Sync {
    /// Scan for peripherals for up to `timeout`, returning candidates advertising any of
    /// `service_filter` (an empty slice scans everything; filtering happens in Rust so that
    /// devices matched by name are still seen).
    async fn scan(
        &self,
        service_filter: &[Uuid],
        timeout: Duration,
    ) -> Result<Vec<DiscoveredPeripheral>, TransportError>;

    /// Connect to the peripheral with this platform id (as returned by [`DiscoveredPeripheral::id`]).
    async fn connect(&self, id: &str) -> Result<Arc<dyn BleConnection>, TransportError>;

    /// Arrivals and removals. Backends without a push API return an empty stream.
    fn watch(&self) -> BoxStream<'static, PeripheralEvent> {
        let _ = self;
        Box::pin(futures_util::stream::empty())
    }
}

/// One open GATT session to a connected peripheral.
#[async_trait]
pub trait BleConnection: Send + Sync {
    /// Discover the GATT service table.
    async fn discover(&self) -> Result<Vec<GattService>, TransportError>;

    /// Subscribe to notifications/indications on a characteristic (writes the CCCD).
    async fn subscribe(&self, service: Uuid, characteristic: Uuid) -> Result<(), TransportError>;

    /// Unsubscribe from a characteristic.
    async fn unsubscribe(&self, service: Uuid, characteristic: Uuid) -> Result<(), TransportError>;

    /// Return the negotiated ATT payload per write (MTU − 3), honouring `target` when the
    /// platform lets the client ask for an MTU. The result is clamped to the ATT range
    /// 20…=509 bytes (MTU 23…=512).
    async fn mtu_payload(&self, target: u16) -> Result<usize, TransportError>;

    /// Write one chunk (at most `mtu_payload` bytes) to a characteristic.
    async fn write(
        &self,
        service: Uuid,
        characteristic: Uuid,
        data: &[u8],
        kind: WriteKind,
    ) -> Result<(), TransportError>;

    /// Read a characteristic value (used for the Device Information service).
    async fn read_characteristic(
        &self,
        service: Uuid,
        characteristic: Uuid,
    ) -> Result<Vec<u8>, TransportError>;

    /// Ask the platform for a high-throughput connection while printing. Best effort:
    /// implementations that cannot change connection parameters return `Ok(())`.
    async fn set_high_priority(&self) -> Result<(), TransportError>;

    /// Notification/indication payloads, in arrival order.
    fn notifications(&self) -> BoxStream<'static, Vec<u8>>;

    /// Yields once when the link goes down (disconnection). The stream ends with the link.
    fn disconnect_events(&self) -> BoxStream<'static, ()>;

    /// Drop the connection.
    async fn disconnect(&self) -> Result<(), TransportError>;
}

/// Clamp a negotiated MTU (or a requested target) to a valid ATT payload size.
pub(crate) fn clamp_payload(mtu: u16) -> usize {
    // Checked arithmetic: u16 MTU minus the 3-byte ATT header cannot underflow because
    // the minimum MTU is 23 (Bluetooth Core Spec Vol 3 Part F, 3.2.8).
    usize::from(mtu).saturating_sub(3).clamp(20, 509)
}
