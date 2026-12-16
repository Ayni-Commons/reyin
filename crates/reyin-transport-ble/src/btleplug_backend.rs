//! `btleplug` backend for Linux, macOS and Windows.
//!
//! btleplug exposes the negotiated MTU but no MTU *request* API, so the profile target
//! applies only where the platform still reports the unknown-MTU default (23) after
//! discovery; macOS and Windows negotiate automatically and BlueZ reports the negotiated
//! value once services are discovered. Connection-parameter updates use the best-effort
//! preset API.

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use btleplug::api::{
    Central, CentralEvent, Characteristic, ConnectionParameterPreset, Manager as _,
    Peripheral as _, ScanFilter, WriteType,
};
use btleplug::platform::{Adapter, Manager, Peripheral};
use futures_core::stream::BoxStream;
use futures_util::StreamExt;
use reyin_model::transport::{PermissionKind, TransportError};
use tokio::sync::OnceCell;
use uuid::Uuid;

use crate::backend::{
    BleBackend, BleConnection, DiscoveredPeripheral, GattCharacteristic, GattProperties,
    GattService, PeripheralEvent, WriteKind, clamp_payload,
};
use crate::core::CONNECT_TIMEOUT;

/// How long `connect` scans for a device that is not in the OS cache. The scan ends as soon
/// as the device is seen; a slower printer is looked for again by the transport core.
const CONNECT_SCAN_TIME: Duration = Duration::from_secs(5);
/// How often that scan checks whether the device has been seen.
const CONNECT_SCAN_POLL: Duration = Duration::from_millis(250);

/// How many platform ids the watch stream remembers for deduplication. Bounds memory
/// against privacy-rotating MAC addresses; the oldest id is evicted past the cap.
const WATCH_SEEN_CAP: usize = 256;

/// Record `id` in `seen`, evicting the oldest entry past [`WATCH_SEEN_CAP`].
fn remember_seen(seen: &mut std::collections::VecDeque<String>, id: String) {
    if seen.len() >= WATCH_SEEN_CAP {
        seen.pop_front();
    }
    seen.push_back(id);
}

/// Desktop BLE backend over `btleplug`.
#[derive(Clone)]
pub struct BtleplugBackend {
    adapter: Arc<OnceCell<Adapter>>,
}

impl BtleplugBackend {
    /// Construct a backend; the platform adapter is opened lazily on first use.
    pub fn new() -> Self {
        Self {
            adapter: Arc::new(OnceCell::new()),
        }
    }

    async fn adapter(&self) -> Result<&Adapter, TransportError> {
        self.adapter
            .get_or_try_init(|| async {
                let manager = Manager::new().await.map_err(map_error)?;
                let adapters = manager.adapters().await.map_err(map_error)?;
                adapters
                    .into_iter()
                    .next()
                    .ok_or(TransportError::Permission(PermissionKind::Bluetooth))
            })
            .await
    }

    async fn find_peripheral(
        &self,
        adapter: &Adapter,
        id: &str,
    ) -> Result<Peripheral, TransportError> {
        for peripheral in adapter.peripherals().await.map_err(map_error)? {
            if peripheral.id().to_string() == id {
                return Ok(peripheral);
            }
        }
        // Not cached: scan until it is seen, for at most CONNECT_SCAN_TIME.
        adapter
            .start_scan(ScanFilter::default())
            .await
            .map_err(map_error)?;
        let deadline = tokio::time::Instant::now() + CONNECT_SCAN_TIME;
        let found = loop {
            let found = adapter
                .peripherals()
                .await
                .map_err(map_error)?
                .into_iter()
                .find(|peripheral| peripheral.id().to_string() == id);
            if found.is_some() || tokio::time::Instant::now() >= deadline {
                break found;
            }
            tokio::time::sleep(CONNECT_SCAN_POLL).await;
        };
        let _ = adapter.stop_scan().await;
        found.ok_or(TransportError::Gone)
    }
}

impl Default for BtleplugBackend {
    fn default() -> Self {
        Self::new()
    }
}

fn not_found(message: String) -> TransportError {
    TransportError::Io(std::io::Error::new(std::io::ErrorKind::NotFound, message))
}

/// The transport error for a btleplug error. CoreBluetooth reports every failed GATT
/// operation as a runtime error and BlueZ as "other": those are link failures, retryable like a
/// broken pipe, never an internal error of Reyin (which would fail the job for good).
fn map_error(error: btleplug::Error) -> TransportError {
    match error {
        btleplug::Error::RuntimeError(message) => TransportError::Pipe(message),
        btleplug::Error::PermissionDenied | btleplug::Error::NoAdapterAvailable => {
            TransportError::Permission(PermissionKind::Bluetooth)
        }
        btleplug::Error::DeviceNotFound | btleplug::Error::NotConnected => TransportError::Gone,
        btleplug::Error::TimedOut(_) => TransportError::Timeout,
        btleplug::Error::NotSupported(_) => TransportError::Unsupported,
        btleplug::Error::NoSuchCharacteristic => not_found("GATT characteristic not found".into()),
        btleplug::Error::Uuid(error) => {
            TransportError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, error))
        }
        btleplug::Error::InvalidBDAddr(error) => {
            TransportError::Io(std::io::Error::new(std::io::ErrorKind::InvalidData, error))
        }
        other => TransportError::Io(std::io::Error::other(other.to_string())),
    }
}

/// The transport error for a failed connect. CoreBluetooth answers a connect the printer did
/// not complete ("Connection failed", "the peripheral disconnected", "no longer available") with
/// a runtime error, and BlueZ with "other": the printer is not there now, so it is looked for
/// and tried again rather than reported as an internal error.
fn connect_error(error: btleplug::Error) -> TransportError {
    match error {
        btleplug::Error::RuntimeError(_) | btleplug::Error::Other(_) => TransportError::Gone,
        other => map_error(other),
    }
}

fn find_characteristic(
    peripheral: &Peripheral,
    service: Uuid,
    uuid: Uuid,
) -> Result<Characteristic, TransportError> {
    peripheral
        .characteristics()
        .into_iter()
        .find(|c| c.uuid == uuid && (service.is_nil() || c.service_uuid == service))
        .ok_or_else(|| not_found(format!("GATT characteristic {uuid} not found")))
}

#[async_trait]
impl BleBackend for BtleplugBackend {
    async fn scan(
        &self,
        _service_filter: &[Uuid],
        timeout: Duration,
    ) -> Result<Vec<DiscoveredPeripheral>, TransportError> {
        let adapter = self.adapter().await?;
        // Scan unfiltered so name-matched devices are still discovered; the provider
        // applies the service/name filter in Rust.
        adapter
            .start_scan(ScanFilter::default())
            .await
            .map_err(map_error)?;
        tokio::time::sleep(timeout).await;
        let _ = adapter.stop_scan().await;
        let peripherals = adapter.peripherals().await.map_err(map_error)?;
        let mut found = Vec::new();
        for peripheral in peripherals {
            let Ok(Some(properties)) = peripheral.properties().await else {
                continue;
            };
            found.push(DiscoveredPeripheral {
                id: peripheral.id().to_string(),
                name: properties.local_name.or(properties.advertisement_name),
                rssi: properties.rssi,
                services: properties.services,
            });
        }
        Ok(found)
    }

    async fn connect(&self, id: &str) -> Result<Arc<dyn BleConnection>, TransportError> {
        let adapter = self.adapter().await?;
        let peripheral = self.find_peripheral(adapter, id).await?;
        peripheral
            .connect_with_timeout(CONNECT_TIMEOUT)
            .await
            .map_err(connect_error)?;
        Ok(Arc::new(BtleplugConnection {
            peripheral,
            adapter: adapter.clone(),
            id: id.to_string(),
        }))
    }

    fn watch(&self) -> BoxStream<'static, PeripheralEvent> {
        let adapter = Arc::clone(&self.adapter);
        Box::pin(
            futures_util::stream::unfold(WatchState::Init { adapter }, |state| async move {
                match state {
                    WatchState::Init { adapter } => {
                        let Ok(adapter) = adapter
                            .get_or_try_init(|| async {
                                let manager = Manager::new().await.map_err(map_error)?;
                                let adapters = manager.adapters().await.map_err(map_error)?;
                                adapters
                                    .into_iter()
                                    .next()
                                    .ok_or(TransportError::Permission(PermissionKind::Bluetooth))
                            })
                            .await
                        else {
                            return None;
                        };
                        if adapter.start_scan(ScanFilter::default()).await.is_err() {
                            return None;
                        }
                        let Ok(events) = adapter.events().await else {
                            return None;
                        };
                        Some((
                            None::<PeripheralEvent>,
                            WatchState::Running {
                                adapter: (*adapter).clone(),
                                events,
                                seen: std::collections::VecDeque::new(),
                            },
                        ))
                    }
                    WatchState::Running {
                        adapter,
                        mut events,
                        mut seen,
                    } => {
                        let event = events.next().await?;
                        match event {
                            CentralEvent::DeviceDiscovered(id)
                            | CentralEvent::DeviceUpdated(id) => {
                                if seen.iter().any(|known| *known == id.to_string()) {
                                    return Some((
                                        None,
                                        WatchState::Running {
                                            adapter,
                                            events,
                                            seen,
                                        },
                                    ));
                                }
                                let Ok(peripheral) = adapter.peripheral(&id).await else {
                                    return Some((
                                        None,
                                        WatchState::Running {
                                            adapter,
                                            events,
                                            seen,
                                        },
                                    ));
                                };
                                let Ok(Some(properties)) = peripheral.properties().await else {
                                    return Some((
                                        None,
                                        WatchState::Running {
                                            adapter,
                                            events,
                                            seen,
                                        },
                                    ));
                                };
                                remember_seen(&mut seen, id.to_string());
                                Some((
                                    Some(PeripheralEvent::Appeared(DiscoveredPeripheral {
                                        id: id.to_string(),
                                        name: properties
                                            .local_name
                                            .or(properties.advertisement_name),
                                        rssi: properties.rssi,
                                        services: properties.services,
                                    })),
                                    WatchState::Running {
                                        adapter,
                                        events,
                                        seen,
                                    },
                                ))
                            }
                            CentralEvent::DeviceDisconnected(id) => {
                                let id = id.to_string();
                                let Some(index) = seen.iter().position(|known| *known == id) else {
                                    return Some((
                                        None,
                                        WatchState::Running {
                                            adapter,
                                            events,
                                            seen,
                                        },
                                    ));
                                };
                                seen.remove(index);
                                Some((
                                    Some(PeripheralEvent::Disappeared(id)),
                                    WatchState::Running {
                                        adapter,
                                        events,
                                        seen,
                                    },
                                ))
                            }
                            _ => Some((
                                None,
                                WatchState::Running {
                                    adapter,
                                    events,
                                    seen,
                                },
                            )),
                        }
                    }
                }
            })
            .filter_map(std::future::ready)
            .boxed(),
        )
    }
}

enum WatchState {
    Init {
        adapter: Arc<OnceCell<Adapter>>,
    },
    Running {
        adapter: Adapter,
        events: std::pin::Pin<Box<dyn futures_core::Stream<Item = CentralEvent> + Send>>,
        seen: std::collections::VecDeque<String>,
    },
}

/// A connected `btleplug` peripheral.
struct BtleplugConnection {
    peripheral: Peripheral,
    adapter: Adapter,
    id: String,
}

#[async_trait]
impl BleConnection for BtleplugConnection {
    async fn discover(&self) -> Result<Vec<GattService>, TransportError> {
        self.peripheral
            .discover_services()
            .await
            .map_err(map_error)?;
        Ok(self
            .peripheral
            .services()
            .into_iter()
            .map(|service| GattService {
                uuid: service.uuid,
                characteristics: service
                    .characteristics
                    .into_iter()
                    .map(|characteristic| GattCharacteristic {
                        uuid: characteristic.uuid,
                        properties: GattProperties {
                            read: characteristic
                                .properties
                                .contains(btleplug::api::CharPropFlags::READ),
                            write: characteristic
                                .properties
                                .contains(btleplug::api::CharPropFlags::WRITE),
                            write_without_response: characteristic
                                .properties
                                .contains(btleplug::api::CharPropFlags::WRITE_WITHOUT_RESPONSE),
                            notify: characteristic
                                .properties
                                .contains(btleplug::api::CharPropFlags::NOTIFY),
                            indicate: characteristic
                                .properties
                                .contains(btleplug::api::CharPropFlags::INDICATE),
                        },
                    })
                    .collect(),
            })
            .collect())
    }

    async fn subscribe(&self, service: Uuid, characteristic: Uuid) -> Result<(), TransportError> {
        let characteristic = find_characteristic(&self.peripheral, service, characteristic)?;
        self.peripheral
            .subscribe(&characteristic)
            .await
            .map_err(map_error)
    }

    async fn unsubscribe(&self, service: Uuid, characteristic: Uuid) -> Result<(), TransportError> {
        let characteristic = find_characteristic(&self.peripheral, service, characteristic)?;
        self.peripheral
            .unsubscribe(&characteristic)
            .await
            .map_err(map_error)
    }

    async fn mtu_payload(&self, target: u16) -> Result<usize, TransportError> {
        let mtu = self.peripheral.mtu();
        // btleplug reports the default 23 when the platform does not know the MTU
        // (e.g. BlueZ before discovery); the profile target replaces it there.
        if mtu <= btleplug::api::DEFAULT_MTU_SIZE {
            Ok(clamp_payload(target))
        } else {
            Ok(clamp_payload(mtu))
        }
    }

    async fn write(
        &self,
        service: Uuid,
        characteristic: Uuid,
        data: &[u8],
        kind: WriteKind,
    ) -> Result<(), TransportError> {
        let characteristic = find_characteristic(&self.peripheral, service, characteristic)?;
        let write_type = match kind {
            WriteKind::WithResponse => WriteType::WithResponse,
            WriteKind::WithoutResponse => WriteType::WithoutResponse,
        };
        self.peripheral
            .write(&characteristic, data, write_type)
            .await
            .map_err(map_error)
    }

    async fn read_characteristic(
        &self,
        service: Uuid,
        characteristic: Uuid,
    ) -> Result<Vec<u8>, TransportError> {
        let characteristic = find_characteristic(&self.peripheral, service, characteristic)?;
        self.peripheral
            .read(&characteristic)
            .await
            .map_err(map_error)
    }

    async fn set_high_priority(&self) -> Result<(), TransportError> {
        match self
            .peripheral
            .request_connection_parameters(ConnectionParameterPreset::ThroughputOptimized)
            .await
        {
            Ok(()) => Ok(()),
            // Best effort where the platform cannot change parameters.
            Err(btleplug::Error::NotSupported(_)) => Ok(()),
            Err(error) => Err(map_error(error)),
        }
    }

    fn notifications(&self) -> BoxStream<'static, Vec<u8>> {
        let peripheral = self.peripheral.clone();
        Box::pin(
            futures_util::stream::once(async move { peripheral.notifications().await })
                .filter_map(|result| std::future::ready(result.ok()))
                .flatten()
                .map(|notification| notification.value),
        )
    }

    fn disconnect_events(&self) -> BoxStream<'static, ()> {
        let id = self.id.clone();
        let adapter = self.adapter.clone();
        Box::pin(
            futures_util::stream::once(async move { adapter.events().await })
                .filter_map(|result| std::future::ready(result.ok()))
                .flatten()
                .filter_map(move |event| {
                    let matches = matches!(event, CentralEvent::DeviceDisconnected(disconnected) if disconnected.to_string() == id);
                    std::future::ready(matches.then_some(()))
                })
                .take(1),
        )
    }

    async fn disconnect(&self) -> Result<(), TransportError> {
        self.peripheral.disconnect().await.map_err(map_error)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::*;

    #[test]
    fn remember_seen_evicts_oldest_past_cap() {
        let mut seen = VecDeque::new();
        for index in 0..WATCH_SEEN_CAP {
            remember_seen(&mut seen, format!("id-{index}"));
        }
        assert_eq!(seen.len(), WATCH_SEEN_CAP);
        assert!(seen.iter().any(|known| known == "id-0"));
        remember_seen(&mut seen, "id-new".to_string());
        assert_eq!(seen.len(), WATCH_SEEN_CAP);
        assert!(!seen.iter().any(|known| known == "id-0"));
        assert!(seen.iter().any(|known| known == "id-1"));
        assert!(seen.iter().any(|known| known == "id-new"));
    }

    /// CoreBluetooth reports a connect the printer did not complete as a runtime error.
    /// It was mapped to `Io`, which the core turns into a non-retryable `E_INTERNAL` that fails
    /// the print. A failed connect is now a printer that is not there (looked for, retried), and
    /// any other runtime error a retryable link failure.
    #[test]
    fn link_failures_are_retryable_never_internal() {
        use reyin_model::error::{Error, ErrorCode};
        let cases = [
            (
                connect_error(btleplug::Error::RuntimeError("Connection failed".into())),
                ErrorCode::ETransportGone,
            ),
            (
                connect_error(btleplug::Error::Other(
                    "le-connection-abort-by-local".into(),
                )),
                ErrorCode::ETransportGone,
            ),
            (
                connect_error(btleplug::Error::TimedOut(CONNECT_TIMEOUT)),
                ErrorCode::ETransportTimeout,
            ),
            (
                map_error(btleplug::Error::RuntimeError(
                    "Peripheral no longer available".into(),
                )),
                ErrorCode::ETransportPipe,
            ),
        ];
        for (transport, code) in cases {
            let error = Error::from(transport);
            assert_eq!(error.code, code, "{error}");
            assert!(error.retryable, "{error}");
        }
        assert_eq!(
            Error::from(connect_error(btleplug::Error::PermissionDenied)).code,
            ErrorCode::EPermissionRequired
        );
    }
}
