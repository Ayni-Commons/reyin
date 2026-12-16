//! In-memory [`BleBackend`] for tests: simulates MTU negotiation, write-without-response
//! flow control, notifications and disconnects without hardware, and printers that advertise
//! only now and then ([`MockDeviceSpec::advertise_every`]).

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use futures_core::stream::BoxStream;
use futures_util::StreamExt;
use reyin_model::transport::TransportError;
use tokio::{sync::Notify, time::Instant};
use uuid::Uuid;

use crate::backend::{BleBackend, BleConnection, DiscoveredPeripheral, GattService, WriteKind};

/// One write recorded by [`MockBackend`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedWrite {
    /// Characteristic the chunk was written to.
    pub characteristic: Uuid,
    /// Write kind used.
    pub kind: WriteKind,
    /// Chunk payload.
    pub data: Vec<u8>,
}

/// A synthetic BLE printer for [`MockBackend`].
#[derive(Clone, Debug)]
pub struct MockDeviceSpec {
    /// Platform id used in `ble:{id}` addresses.
    pub id: String,
    /// Advertised name.
    pub name: Option<String>,
    /// Advertised RSSI.
    pub rssi: Option<i16>,
    /// Advertised service UUIDs.
    pub advertised_services: Vec<Uuid>,
    /// GATT table returned by discovery.
    pub gatt: Vec<GattService>,
    /// Negotiated ATT MTU; `None` lets the request target win.
    pub mtu: Option<u16>,
    /// How many write-without-response chunks may be pending before writes block
    /// (simulating `onCharacteristicWrite` / `canSendWriteWithoutResponse` back-pressure).
    pub write_window: usize,
    /// Values readable per characteristic UUID (e.g. Device Information strings).
    pub read_values: HashMap<Uuid, Vec<u8>>,
    /// How often the device advertises; `None` advertises all the time. With an interval the
    /// device behaves like a slow printer on a real radio: it advertises at every whole
    /// multiple of the interval after the backend was made; a scan sees it only when one of
    /// those falls inside the scan window; a connect needs the platform to have seen it since
    /// it last forgot ([`MockBackend::forget_seen`]), and waits for the next advertisement.
    pub advertise_every: Option<Duration>,
}

impl MockDeviceSpec {
    /// A device with sane defaults: MTU 185, an unbounded write window.
    pub fn new(id: impl Into<String>, gatt: Vec<GattService>) -> Self {
        Self {
            id: id.into(),
            name: None,
            rssi: None,
            advertised_services: Vec::new(),
            gatt,
            mtu: Some(185),
            write_window: usize::MAX,
            read_values: HashMap::new(),
            advertise_every: None,
        }
    }
}

/// The first advertisement at or after `at` of a device advertising every `every` since `epoch`
/// (never `epoch` itself: the first one is one interval in).
fn next_advertisement(epoch: Instant, every: Duration, at: Instant) -> Instant {
    let every_ns = every.as_nanos().max(1);
    let since = at.saturating_duration_since(epoch).as_nanos();
    let count = since.div_ceil(every_ns).max(1);
    let offset = u64::try_from(count.saturating_mul(every_ns)).unwrap_or(u64::MAX);
    epoch + Duration::from_nanos(offset)
}

struct ConnectionState {
    notifications: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
    disconnect: tokio::sync::watch::Sender<bool>,
    slot_freed: Arc<Notify>,
    pending_without_response: usize,
    connected: bool,
    subscribers: Vec<Uuid>,
    writes: Vec<RecordedWrite>,
}

struct Inner {
    devices: HashMap<String, MockDeviceSpec>,
    connections: HashMap<String, Arc<Mutex<ConnectionState>>>,
    /// When the slow devices' advertising clock started.
    epoch: Instant,
    /// The slow devices the platform has seen since it last forgot.
    seen: HashSet<String>,
}

/// A mock backend driving [`super::BleProvider`] in tests.
#[derive(Clone)]
pub struct MockBackend {
    inner: Arc<Mutex<Inner>>,
}

impl std::fmt::Debug for MockBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MockBackend").finish_non_exhaustive()
    }
}

impl MockBackend {
    /// Create a backend with the given synthetic devices.
    pub fn new(devices: Vec<MockDeviceSpec>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                devices: devices
                    .into_iter()
                    .map(|device| (device.id.clone(), device))
                    .collect(),
                connections: HashMap::new(),
                epoch: Instant::now(),
                seen: HashSet::new(),
            })),
        }
    }

    /// Forget the slow devices seen so far, as a platform does with a new adapter, after an
    /// app restart, or when a new scan starts (iOS keeps only connected peripherals then).
    pub fn forget_seen(&self) {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .seen
            .clear();
    }

    /// Deliver a notification payload to the device's open connection. A no-op when the
    /// device is not connected.
    pub fn inject_notification(&self, device_id: &str, data: Vec<u8>) {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(connection) = inner.connections.get(device_id) else {
            return;
        };
        let connection = connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if connection.connected {
            // Errors only mean the receiver was dropped; treat as disconnected.
            let _ = connection.notifications.send(data);
        }
    }

    /// Complete `count` pending write-without-response chunks, unblocking writers.
    pub fn complete_writes(&self, device_id: &str, count: usize) {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(connection) = inner.connections.get(device_id) else {
            return;
        };
        let mut connection = connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        connection.pending_without_response =
            connection.pending_without_response.saturating_sub(count);
        connection.slot_freed.notify_waiters();
    }

    /// Simulate a link loss: pending and future I/O fails with [`TransportError::Gone`]
    /// and the disconnect event fires.
    pub fn drop_link(&self, device_id: &str) {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(connection) = inner.connections.get(device_id) else {
            return;
        };
        let mut connection = connection
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if connection.connected {
            connection.connected = false;
            let _ = connection.disconnect.send(false);
        }
    }

    /// Whether the device currently has an open connection.
    pub fn is_connected(&self, device_id: &str) -> bool {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.connections.get(device_id).is_some_and(|connection| {
            connection
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .connected
        })
    }

    /// All writes recorded for the device's open connection, in order.
    pub fn recorded_writes(&self, device_id: &str) -> Vec<RecordedWrite> {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner
            .connections
            .get(device_id)
            .map(|connection| {
                connection
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .writes
                    .clone()
            })
            .unwrap_or_default()
    }

    /// Characteristics the device's open connection is subscribed to.
    pub fn subscribers(&self, device_id: &str) -> Vec<Uuid> {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner
            .connections
            .get(device_id)
            .map(|connection| {
                connection
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .subscribers
                    .clone()
            })
            .unwrap_or_default()
    }
}

#[async_trait]
impl BleBackend for MockBackend {
    async fn scan(
        &self,
        _service_filter: &[Uuid],
        timeout: Duration,
    ) -> Result<Vec<DiscoveredPeripheral>, TransportError> {
        let start = Instant::now();
        let slow = {
            let inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            inner
                .devices
                .values()
                .any(|device| device.advertise_every.is_some())
        };
        // Only a radio with slow printers on it is timed; the others answer at once.
        if slow {
            tokio::time::sleep(timeout).await;
        }
        let end = start + if slow { timeout } else { Duration::ZERO };
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let epoch = inner.epoch;
        let heard: Vec<MockDeviceSpec> = inner
            .devices
            .values()
            .filter(|device| {
                device
                    .advertise_every
                    .is_none_or(|every| next_advertisement(epoch, every, start) <= end)
            })
            .cloned()
            .collect();
        for device in heard.iter().filter(|d| d.advertise_every.is_some()) {
            inner.seen.insert(device.id.clone());
        }
        Ok(heard
            .iter()
            .map(|device| DiscoveredPeripheral {
                id: device.id.clone(),
                name: device.name.clone(),
                rssi: device.rssi,
                services: device.advertised_services.clone(),
            })
            .collect())
    }

    async fn connect(&self, id: &str) -> Result<Arc<dyn BleConnection>, TransportError> {
        let wait = {
            let inner = self
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let device = inner.devices.get(id).ok_or(TransportError::Gone)?;
            match device.advertise_every {
                // The platform connects only to a device it has seen, on its next advertisement.
                Some(_) if !inner.seen.contains(id) => return Err(TransportError::Gone),
                Some(every) => Some(next_advertisement(inner.epoch, every, Instant::now())),
                None => None,
            }
        };
        if let Some(at) = wait {
            tokio::time::sleep_until(at).await;
        }
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let device = inner.devices.get(id).cloned().ok_or(TransportError::Gone)?;
        if inner.connections.get(id).is_some_and(|connection| {
            connection
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .connected
        }) {
            return Err(TransportError::Busy(format!(
                "mock device {id} is already connected"
            )));
        }
        let (notifications_tx, notifications_rx) = tokio::sync::mpsc::unbounded_channel();
        let (disconnect_tx, disconnect_rx) = tokio::sync::watch::channel(true);
        let state = Arc::new(Mutex::new(ConnectionState {
            notifications: notifications_tx,
            disconnect: disconnect_tx,
            slot_freed: Arc::new(Notify::new()),
            pending_without_response: 0,
            connected: true,
            subscribers: Vec::new(),
            writes: Vec::new(),
        }));
        inner.connections.insert(id.to_string(), Arc::clone(&state));
        Ok(Arc::new(MockConnection {
            id: id.to_string(),
            spec: device,
            state,
            notifications_rx: Mutex::new(Some(notifications_rx)),
            disconnect_rx: Mutex::new(disconnect_rx),
        }))
    }
}

/// Connection half handed out by [`MockBackend`].
pub struct MockConnection {
    id: String,
    spec: MockDeviceSpec,
    state: Arc<Mutex<ConnectionState>>,
    notifications_rx: Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>>>,
    disconnect_rx: Mutex<tokio::sync::watch::Receiver<bool>>,
}

impl MockConnection {
    fn lock_state(&self) -> std::sync::MutexGuard<'_, ConnectionState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn ensure_connected(&self) -> Result<(), TransportError> {
        if self.lock_state().connected {
            Ok(())
        } else {
            Err(TransportError::Gone)
        }
    }
}

impl std::fmt::Debug for MockConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MockConnection")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

#[async_trait]
impl BleConnection for MockConnection {
    async fn discover(&self) -> Result<Vec<GattService>, TransportError> {
        self.ensure_connected()?;
        Ok(self.spec.gatt.clone())
    }

    async fn subscribe(&self, _service: Uuid, characteristic: Uuid) -> Result<(), TransportError> {
        self.ensure_connected()?;
        self.lock_state().subscribers.push(characteristic);
        Ok(())
    }

    async fn unsubscribe(
        &self,
        _service: Uuid,
        characteristic: Uuid,
    ) -> Result<(), TransportError> {
        self.ensure_connected()?;
        self.lock_state()
            .subscribers
            .retain(|uuid| *uuid != characteristic);
        Ok(())
    }

    async fn mtu_payload(&self, target: u16) -> Result<usize, TransportError> {
        self.ensure_connected()?;
        let mtu = self.spec.mtu.unwrap_or(target);
        Ok(crate::backend::clamp_payload(mtu))
    }

    async fn write(
        &self,
        _service: Uuid,
        characteristic: Uuid,
        data: &[u8],
        kind: WriteKind,
    ) -> Result<(), TransportError> {
        self.ensure_connected()?;
        if kind == WriteKind::WithoutResponse {
            // Honour the flow-control window: block until the host completes chunks.
            loop {
                let notify = {
                    let mut state = self.lock_state();
                    if !state.connected {
                        return Err(TransportError::Gone);
                    }
                    if state.pending_without_response < self.spec.write_window {
                        state.pending_without_response += 1;
                        state.writes.push(RecordedWrite {
                            characteristic,
                            kind,
                            data: data.to_vec(),
                        });
                        return Ok(());
                    }
                    Arc::clone(&state.slot_freed)
                };
                notify.notified().await;
            }
        }
        self.lock_state().writes.push(RecordedWrite {
            characteristic,
            kind,
            data: data.to_vec(),
        });
        Ok(())
    }

    async fn read_characteristic(
        &self,
        _service: Uuid,
        characteristic: Uuid,
    ) -> Result<Vec<u8>, TransportError> {
        self.ensure_connected()?;
        self.spec
            .read_values
            .get(&characteristic)
            .cloned()
            .ok_or_else(|| {
                TransportError::Io(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    format!("mock characteristic {characteristic} is not readable"),
                ))
            })
    }

    async fn set_high_priority(&self) -> Result<(), TransportError> {
        self.ensure_connected()
    }

    fn notifications(&self) -> BoxStream<'static, Vec<u8>> {
        let receiver = self
            .notifications_rx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        match receiver {
            Some(receiver) => futures_util::stream::unfold(receiver, |mut receiver| async move {
                receiver.recv().await.map(|data| (data, receiver))
            })
            .boxed(),
            None => futures_util::stream::empty().boxed(),
        }
    }

    fn disconnect_events(&self) -> BoxStream<'static, ()> {
        let receiver = self
            .disconnect_rx
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        // Yields once when the link goes down, then ends — matching the trait
        // contract that the stream ends with the link.
        futures_util::stream::unfold((receiver, false), |(mut receiver, fired)| async move {
            if fired {
                return None;
            }
            if *receiver.borrow_and_update() {
                receiver.changed().await.ok()?;
            }
            Some(((), (receiver, true)))
        })
        .boxed()
    }

    async fn disconnect(&self) -> Result<(), TransportError> {
        let mut state = self.lock_state();
        if state.connected {
            state.connected = false;
            let _ = state.disconnect.send(false);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use futures_util::StreamExt;

    use super::*;

    #[tokio::test]
    async fn disconnect_events_yield_once_then_end() {
        let backend = MockBackend::new(vec![MockDeviceSpec::new("dev-1", Vec::new())]);
        let connection = backend.connect("dev-1").await.unwrap();
        let mut events = connection.disconnect_events();
        backend.drop_link("dev-1");
        assert_eq!(events.next().await, Some(()));
        assert_eq!(
            events.next().await,
            None,
            "disconnect event stream must end with the link"
        );
    }

    #[tokio::test]
    async fn disconnect_events_yield_once_when_link_already_down() {
        let backend = MockBackend::new(vec![MockDeviceSpec::new("dev-1", Vec::new())]);
        let connection = backend.connect("dev-1").await.unwrap();
        backend.drop_link("dev-1");
        let events: Vec<()> = connection.disconnect_events().collect().await;
        assert_eq!(events.len(), 1);
    }
}
