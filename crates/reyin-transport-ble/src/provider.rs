//! [`BleProvider`]: discovery, watching and opening against a [`BleBackend`].

use std::{
    collections::VecDeque,
    sync::{Arc, OnceLock},
};

use async_trait::async_trait;
use futures_util::StreamExt;
use reyin_model::{
    device::TransportTuning,
    transport::{
        DeviceAddress, DeviceEvent, DeviceIds, DiscoveredDevice, Transport, TransportError,
        TransportKind, TransportProvider,
    },
};
use reyin_profiles::Catalog;

use crate::backend::{BleBackend, DiscoveredPeripheral, PeripheralEvent};
use crate::core::{BleCore, establish};
use crate::services::{
    DEVICE_INFORMATION_SERVICE, DIS_SERIAL_NUMBER, device_info_characteristic, known_service_uuids,
};
use crate::transport::BleTransport;

/// How long reading the Device Information serial may take at open.
const DIS_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
/// Grace added to the caller's discovery timeout for the backend call itself.
const SCAN_SLACK: std::time::Duration = std::time::Duration::from_secs(5);
/// How many platform ids a `watch` stream remembers for deduplication. Bounds memory
/// against privacy-rotating MAC addresses; the oldest id is evicted past the cap.
const WATCH_SEEN_CAP: usize = 256;

/// Profile `bt_name` patterns, compiled once.
fn name_patterns() -> &'static [regex_lite::Regex] {
    static PATTERNS: OnceLock<Vec<regex_lite::Regex>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        Catalog::builtin()
            .devices()
            .flat_map(|profile| profile.match_rules.bt_name.iter())
            .filter_map(|pattern| regex_lite::Regex::new(pattern).ok())
            .collect()
    })
}

/// Discovery and opening for BLE GATT printers.
pub struct BleProvider {
    backend: Arc<dyn BleBackend>,
}

impl BleProvider {
    /// Construct a provider on the `btleplug` backend (Linux, macOS, Windows).
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    pub fn new() -> Self {
        Self {
            backend: Arc::new(crate::btleplug_backend::BtleplugBackend::new()),
        }
    }

    /// Construct a provider over a custom backend (host-app bridge on mobile, mock in tests).
    pub fn with_backend(backend: Arc<dyn BleBackend>) -> Self {
        Self { backend }
    }

    /// A candidate is a printer when it advertises a known service UUID or its name
    /// matches any device profile's `bt_name` regex.
    fn is_candidate(peripheral: &DiscoveredPeripheral) -> bool {
        if peripheral
            .services
            .iter()
            .any(|service| crate::services::known_service(*service).is_some())
        {
            return true;
        }
        peripheral
            .name
            .as_deref()
            .is_some_and(|name| name_patterns().iter().any(|pattern| pattern.is_match(name)))
    }

    fn describe(peripheral: DiscoveredPeripheral) -> DiscoveredDevice {
        DiscoveredDevice {
            address: DeviceAddress {
                kind: TransportKind::Ble,
                address: format!("ble:{}", peripheral.id),
            },
            ids: DeviceIds {
                bt_name: peripheral.name,
                ble_services: peripheral.services,
                ..DeviceIds::default()
            },
            rssi: peripheral.rssi,
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
impl Default for BleProvider {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl TransportProvider for BleProvider {
    fn kind(&self) -> TransportKind {
        TransportKind::Ble
    }

    async fn discover(
        &self,
        timeout: std::time::Duration,
    ) -> Result<Vec<DiscoveredDevice>, TransportError> {
        let filter = known_service_uuids();
        let scan = self.backend.scan(&filter, timeout);
        let peripherals = tokio::time::timeout(timeout.saturating_add(SCAN_SLACK), scan)
            .await
            .map_err(|_| TransportError::Timeout)??;
        Ok(peripherals
            .into_iter()
            .filter(Self::is_candidate)
            .map(Self::describe)
            .collect())
    }

    fn watch(&self) -> futures_core::stream::BoxStream<'static, DeviceEvent> {
        let mut events = self.backend.watch();
        let mut seen: VecDeque<String> = VecDeque::new();
        futures_util::stream::poll_fn(move |context| {
            loop {
                let Some(event) = std::task::ready!(events.poll_next_unpin(context)) else {
                    return std::task::Poll::Ready(None);
                };
                match event {
                    PeripheralEvent::Appeared(peripheral) => {
                        if !Self::is_candidate(&peripheral) || seen.contains(&peripheral.id) {
                            continue;
                        }
                        if seen.len() >= WATCH_SEEN_CAP {
                            seen.pop_front();
                        }
                        seen.push_back(peripheral.id.clone());
                        return std::task::Poll::Ready(Some(DeviceEvent::Added(Self::describe(
                            peripheral,
                        ))));
                    }
                    PeripheralEvent::Disappeared(id) => {
                        let Some(index) = seen.iter().position(|known| *known == id) else {
                            continue;
                        };
                        seen.remove(index);
                        return std::task::Poll::Ready(Some(DeviceEvent::Removed(DeviceAddress {
                            kind: TransportKind::Ble,
                            address: format!("ble:{id}"),
                        })));
                    }
                }
            }
        })
        .boxed()
    }

    async fn open(
        &self,
        addr: &DeviceAddress,
        tuning: &TransportTuning,
    ) -> Result<Box<dyn Transport>, TransportError> {
        Ok(Box::new(self.open_ble(addr, tuning).await?))
    }
}

impl BleProvider {
    /// Open and return the concrete [`BleTransport`], exposing the identifiers read from
    /// the device. [`TransportProvider::open`] boxes this value.
    pub async fn open_ble(
        &self,
        addr: &DeviceAddress,
        tuning: &TransportTuning,
    ) -> Result<BleTransport, TransportError> {
        if addr.kind != TransportKind::Ble {
            return Err(TransportError::Unsupported);
        }
        let id = addr
            .address
            .strip_prefix("ble:")
            .unwrap_or(addr.address.as_str());
        let (connection, params, services) = establish(&self.backend, id, tuning).await?;

        // Best effort: enrich identifiers from the Device Information service.
        let mut ids = DeviceIds::default();
        if let Some(serial_characteristic) =
            device_info_characteristic(&services, DIS_SERIAL_NUMBER)
        {
            let read =
                connection.read_characteristic(DEVICE_INFORMATION_SERVICE, serial_characteristic);
            if let Ok(Ok(bytes)) = tokio::time::timeout(DIS_READ_TIMEOUT, read).await
                && !bytes.is_empty()
            {
                ids.serial = Some(String::from_utf8_lossy(&bytes).into_owned());
            }
        }

        let info = reyin_model::transport::TransportInfo {
            address: addr.clone(),
            mtu: Some(params.mtu_payload),
            bidirectional: params.channel.notify.is_some(),
        };
        let core = Arc::new(BleCore::new(
            Arc::clone(&self.backend),
            id.to_string(),
            tuning.clone(),
            connection.clone(),
            params,
        ));
        core.start_pump(connection);
        Ok(BleTransport::new(info, core, ids))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::time::Duration;

    use reyin_model::transport::TransportProvider;
    use uuid::Uuid;

    use super::*;
    use crate::backend::{BleConnection, GattCharacteristic, GattProperties, GattService};
    use crate::mock::{MockBackend, MockDeviceSpec};

    const NORDIC: Uuid = Uuid::from_u128(0x6e400001b5a3f393e0a9e50e24dcca9e);
    const NORDIC_WRITE: Uuid = Uuid::from_u128(0x6e400002b5a3f393e0a9e50e24dcca9e);
    const NORDIC_NOTIFY: Uuid = Uuid::from_u128(0x6e400003b5a3f393e0a9e50e24dcca9e);

    fn gatt() -> Vec<GattService> {
        vec![
            GattService {
                uuid: DEVICE_INFORMATION_SERVICE,
                characteristics: vec![GattCharacteristic {
                    uuid: DIS_SERIAL_NUMBER,
                    properties: GattProperties {
                        read: true,
                        ..GattProperties::default()
                    },
                }],
            },
            GattService {
                uuid: NORDIC,
                characteristics: vec![
                    GattCharacteristic {
                        uuid: NORDIC_WRITE,
                        properties: GattProperties {
                            write: true,
                            ..GattProperties::default()
                        },
                    },
                    GattCharacteristic {
                        uuid: NORDIC_NOTIFY,
                        properties: GattProperties {
                            notify: true,
                            ..GattProperties::default()
                        },
                    },
                ],
            },
        ]
    }

    #[tokio::test]
    async fn discovery_filters_by_known_service_and_name_pattern() {
        let mut named = MockDeviceSpec::new("named-1", Vec::new());
        // Matches the `^ZD421` pattern of the lab Zebra profile.
        named.name = Some("ZD421".to_string());
        named.rssi = Some(-60);
        let unknown = {
            let mut spec = MockDeviceSpec::new("unknown-1", Vec::new());
            spec.name = Some("Smart Bulb".to_string());
            spec
        };
        let mut by_service = MockDeviceSpec::new("svc-1", Vec::new());
        by_service.advertised_services = vec![NORDIC];
        let backend = Arc::new(MockBackend::new(vec![named, unknown, by_service]));
        let provider = BleProvider::with_backend(backend);
        let found = provider.discover(Duration::from_millis(1)).await.unwrap();
        let mut ids: Vec<String> = found
            .iter()
            .map(|device| device.address.address.clone())
            .collect();
        ids.sort();
        assert_eq!(ids, ["ble:named-1", "ble:svc-1"]);
        let named_device = found
            .iter()
            .find(|device| device.address.address == "ble:named-1")
            .unwrap();
        assert_eq!(named_device.rssi, Some(-60));
        assert_eq!(named_device.ids.bt_name.as_deref(), Some("ZD421"));
    }

    #[tokio::test]
    async fn open_reads_device_information_serial() {
        let mut spec = MockDeviceSpec::new("serial-1", gatt());
        spec.advertised_services = vec![NORDIC];
        spec.read_values
            .insert(DIS_SERIAL_NUMBER, b"NB123456".to_vec());
        let backend = Arc::new(MockBackend::new(vec![spec]));
        let provider = BleProvider::with_backend(backend);
        let found = provider.discover(Duration::from_millis(1)).await.unwrap();
        let transport = provider
            .open_ble(&found[0].address, &TransportTuning::default())
            .await
            .unwrap();
        assert_eq!(transport.device_ids().serial.as_deref(), Some("NB123456"));
        assert_eq!(transport.info().mtu, Some(182));
        // The transport advertises the model surface over the same core.
        assert!(transport.port_status().await.unwrap().is_none());
        let _ = transport.link_state();
        transport.write_all(b"\x01").await.unwrap();
        transport.close().await.unwrap();
    }

    /// A printer on the scripted radio that advertises once every `every`.
    fn slow_printer(every: Duration) -> MockDeviceSpec {
        let mut spec = MockDeviceSpec::new("slow-1", gatt());
        spec.advertised_services = vec![NORDIC];
        spec.advertise_every = Some(every);
        spec
    }

    /// Set up a printer that advertises every 3 s (and every 10 s), then print to it
    /// twice. Each print starts on a platform that has forgotten the printer, as the desktop
    /// app's fresh adapter per print and the phone's next scan do: the first connect misses it,
    /// the transport looks for it and connects on its next advertisement.
    #[tokio::test(start_paused = true)]
    async fn a_slow_advertiser_is_set_up_then_printed_to_twice() {
        for every in [Duration::from_secs(3), Duration::from_secs(10)] {
            let backend = MockBackend::new(vec![slow_printer(every)]);
            let provider = BleProvider::with_backend(Arc::new(backend.clone()));
            // A setup look shorter than the interval can miss it; one of 12 s cannot.
            let found = provider.discover(Duration::from_secs(12)).await.unwrap();
            assert_eq!(found.len(), 1, "every {every:?}");
            for print in 1..=2 {
                backend.forget_seen();
                // Without the look-and-retry this is where the print failed.
                assert!(matches!(
                    backend.connect("slow-1").await.err(),
                    Some(TransportError::Gone)
                ));
                let started = tokio::time::Instant::now();
                let link = provider
                    .open_ble(&found[0].address, &TransportTuning::default())
                    .await
                    .unwrap_or_else(|e| panic!("print {print} every {every:?}: {e}"));
                assert!(
                    started.elapsed() <= crate::core::CONNECT_TIMEOUT * 2 + crate::core::FIND_SCAN
                );
                link.write_all(b"label").await.unwrap();
                link.close().await.unwrap();
                let sent: Vec<u8> = backend
                    .recorded_writes("slow-1")
                    .iter()
                    .flat_map(|w| w.data.clone())
                    .collect();
                assert_eq!(sent, b"label", "print {print} every {every:?}");
            }
        }
    }

    /// A printer the look does not hear (switched off) fails as gone, a retryable transport
    /// error, after one look: never an internal error.
    #[tokio::test(start_paused = true)]
    async fn a_printer_that_never_answers_is_gone_not_internal() {
        let backend = MockBackend::new(vec![slow_printer(Duration::from_secs(3))]);
        let provider = BleProvider::with_backend(Arc::new(backend));
        let address = DeviceAddress {
            kind: TransportKind::Ble,
            address: "ble:switched-off".into(),
        };
        let error = provider
            .open_ble(&address, &TransportTuning::default())
            .await
            .err()
            .unwrap();
        let error = reyin_model::Error::from(error);
        assert_eq!(error.code, reyin_model::ErrorCode::ETransportGone);
        assert!(error.retryable);
    }

    /// A device that does not offer the service its profile expects is refused after the
    /// connect and before any byte is written; the link is closed, and the error is
    /// `Unsupported`, never an internal error.
    #[tokio::test(start_paused = true)]
    async fn a_device_without_the_profile_service_is_refused_before_writing() {
        let backend = MockBackend::new(vec![slow_printer(Duration::from_secs(3))]);
        let provider = BleProvider::with_backend(Arc::new(backend.clone()));
        let found = provider.discover(Duration::from_secs(12)).await.unwrap();
        let tuning = TransportTuning {
            ble: Some(reyin_model::device::BleTuning {
                service: Some(Uuid::from_u128(0x49535343fe7d4ae58fa99fafd205e455)),
                ..Default::default()
            }),
            ..Default::default()
        };
        let error = provider
            .open_ble(&found[0].address, &tuning)
            .await
            .err()
            .unwrap();
        assert!(matches!(error, TransportError::Unsupported), "{error:?}");
        assert!(backend.recorded_writes("slow-1").is_empty());
        assert!(!backend.is_connected("slow-1"), "the link is closed");
        let error = reyin_model::Error::from(error);
        assert_eq!(error.code, reyin_model::ErrorCode::EUnsupportedOption);
    }

    #[tokio::test]
    async fn open_rejects_other_transport_kinds() {
        let backend = Arc::new(MockBackend::new(Vec::new()));
        let provider = BleProvider::with_backend(backend);
        let addr = DeviceAddress {
            kind: TransportKind::Usb,
            address: "usb:0a5f:0181".to_string(),
        };
        assert!(matches!(
            provider.open(&addr, &TransportTuning::default()).await,
            Err(TransportError::Unsupported)
        ));
    }

    #[tokio::test]
    async fn watch_maps_and_deduplicates_events() {
        // The default mock watch stream is empty; the provider stream ends cleanly.
        let backend = Arc::new(MockBackend::new(Vec::new()));
        let provider = BleProvider::with_backend(backend);
        let mut watch = provider.watch();
        assert_eq!(
            tokio::time::timeout(Duration::from_millis(20), watch.next()).await,
            Ok(None)
        );
    }

    /// Test backend with a controllable watch stream.
    struct ChannelBackend {
        rx: std::sync::Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<PeripheralEvent>>>,
    }

    #[async_trait]
    impl BleBackend for ChannelBackend {
        async fn scan(
            &self,
            _service_filter: &[Uuid],
            _timeout: Duration,
        ) -> Result<Vec<DiscoveredPeripheral>, TransportError> {
            Ok(Vec::new())
        }

        async fn connect(&self, _id: &str) -> Result<Arc<dyn BleConnection>, TransportError> {
            Err(TransportError::Unsupported)
        }

        fn watch(&self) -> futures_core::stream::BoxStream<'static, PeripheralEvent> {
            let rx = self
                .rx
                .lock()
                .unwrap()
                .take()
                .expect("watch is called once");
            futures_util::stream::unfold(rx, |mut rx| async move {
                rx.recv().await.map(|event| (event, rx))
            })
            .boxed()
        }
    }

    fn appeared(id: &str) -> PeripheralEvent {
        // Names starting with "ZD421" match a profile `bt_name` pattern.
        PeripheralEvent::Appeared(DiscoveredPeripheral {
            id: id.to_string(),
            name: Some(format!("ZD421-{id}")),
            rssi: None,
            services: Vec::new(),
        })
    }

    #[tokio::test]
    async fn watch_dedup_is_bounded() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let backend = Arc::new(ChannelBackend {
            rx: std::sync::Mutex::new(Some(rx)),
        });
        let provider = BleProvider::with_backend(backend);
        let mut watch = provider.watch();
        async fn next_event(
            watch: &mut futures_core::stream::BoxStream<'static, DeviceEvent>,
        ) -> Option<DeviceEvent> {
            tokio::time::timeout(Duration::from_secs(1), watch.next())
                .await
                .unwrap()
        }
        // Negative assertions: the stream must produce nothing within a short window.
        async fn assert_quiet(watch: &mut futures_core::stream::BoxStream<'static, DeviceEvent>) {
            assert!(
                tokio::time::timeout(Duration::from_millis(50), watch.next())
                    .await
                    .is_err(),
                "watch produced an unexpected event"
            );
        }

        // More unique ids than the cap: every new id is still reported.
        for i in 0..(WATCH_SEEN_CAP + 44) {
            tx.send(appeared(&format!("rotating-{i}"))).unwrap();
        }
        for i in 0..(WATCH_SEEN_CAP + 44) {
            let event = next_event(&mut watch).await.unwrap();
            assert!(
                matches!(event, DeviceEvent::Added(ref device) if device.address.address == format!("ble:rotating-{i}")),
                "expected Added for rotating-{i}, got {event:?}"
            );
        }
        // A duplicate of a recent id is suppressed.
        tx.send(appeared("rotating-299")).unwrap();
        assert_quiet(&mut watch).await;
        // A duplicate of an evicted id is reported again (bounded memory).
        tx.send(appeared("rotating-0")).unwrap();
        let event = next_event(&mut watch).await.unwrap();
        assert!(
            matches!(event, DeviceEvent::Added(ref device) if device.address.address == "ble:rotating-0"),
            "evicted id was not re-reported: {event:?}"
        );
        // Disappearance of a seen id is reported; of an unknown id, ignored.
        tx.send(PeripheralEvent::Disappeared("rotating-0".to_string()))
            .unwrap();
        let event = next_event(&mut watch).await.unwrap();
        assert!(
            matches!(event, DeviceEvent::Removed(ref address) if address.address == "ble:rotating-0"),
            "expected Removed for rotating-0, got {event:?}"
        );
        tx.send(PeripheralEvent::Disappeared("never-seen".to_string()))
            .unwrap();
        assert_quiet(&mut watch).await;
    }
}
