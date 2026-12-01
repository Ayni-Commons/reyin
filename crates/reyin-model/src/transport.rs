//! The transport contract (async).

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::device::TransportTuning;

/// Kind of link.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TransportKind {
    /// USB printer class.
    Usb,
    /// Bluetooth Classic (SPP/RFCOMM).
    BtClassic,
    /// Bluetooth Low Energy (GATT).
    Ble,
    /// TCP (raw 9100).
    Tcp,
    /// The simulator.
    Sim,
}

/// Where a device is: `usb:0a5f:0181:SERIAL`, `bt:AA:BB:…`, `ble:<id>`, `tcp:10.0.0.5:9100`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DeviceAddress {
    /// Link kind.
    pub kind: TransportKind,
    /// Address within the kind.
    pub address: String,
}

/// Identifiers a transport can read without talking to the printer's language.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DeviceIds {
    /// USB vendor id.
    pub usb_vid: Option<u16>,
    /// USB product id.
    pub usb_pid: Option<u16>,
    /// USB product string (iProduct), when the device provides one.
    #[serde(default)]
    pub usb_product: Option<String>,
    /// USB manufacturer string (iManufacturer), when the device provides one.
    #[serde(default)]
    pub usb_manufacturer: Option<String>,
    /// USB device release number (bcdDevice).
    #[serde(default)]
    pub usb_bcd_device: Option<u16>,
    /// Raw IEEE 1284 device id string.
    pub ieee1284: Option<String>,
    /// Bluetooth name.
    pub bt_name: Option<String>,
    /// Advertised BLE services.
    pub ble_services: Vec<uuid::Uuid>,
    /// Serial number.
    pub serial: Option<String>,
}

/// A device found during discovery.
#[derive(Clone, Debug, PartialEq)]
pub struct DiscoveredDevice {
    /// Address.
    pub address: DeviceAddress,
    /// Identifiers.
    pub ids: DeviceIds,
    /// Signal strength for radio links.
    pub rssi: Option<i16>,
}

/// Health of a link.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum LinkState {
    /// Working.
    Up,
    /// Working with errors or retries.
    Degraded,
    /// Lost.
    Down,
}

/// Facts about an open link.
#[derive(Clone, Debug, PartialEq)]
pub struct TransportInfo {
    /// Address.
    pub address: DeviceAddress,
    /// Largest single write, if limited (BLE).
    pub mtu: Option<usize>,
    /// Whether replies can be read.
    pub bidirectional: bool,
}

/// USB `GET_PORT_STATUS` bits.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct PortStatus {
    /// Paper empty.
    pub paper_empty: bool,
    /// Selected (online).
    pub selected: bool,
    /// Error.
    pub error: bool,
}

/// What the OS must allow first.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PermissionKind {
    /// USB device access.
    Usb,
    /// Bluetooth access.
    Bluetooth,
    /// Location (needed for BLE scanning on some Android versions).
    Location,
    /// Local network access (iOS, macOS).
    LocalNetwork,
}

/// Transport errors.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum TransportError {
    /// Timed out.
    #[error("timeout")]
    Timeout,
    /// Unplugged, out of range, ENODEV.
    #[error("device gone")]
    Gone,
    /// Stall, EPIPE, CRC.
    #[error("pipe error: {0}")]
    Pipe(String),
    /// Claimed by another driver or process.
    #[error("busy: {0}")]
    Busy(String),
    /// The OS needs a permission first.
    #[error("permission required: {0:?}")]
    Permission(PermissionKind),
    /// Not available on this platform.
    #[error("unsupported on this platform")]
    Unsupported,
    /// Other I/O error.
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

impl From<TransportError> for crate::error::Error {
    fn from(e: TransportError) -> Self {
        use crate::error::{Error, ErrorCode};
        let (code, retryable) = match &e {
            TransportError::Timeout => (ErrorCode::ETransportTimeout, true),
            TransportError::Gone => (ErrorCode::ETransportGone, true),
            TransportError::Pipe(_) => (ErrorCode::ETransportPipe, true),
            TransportError::Busy(_) => (ErrorCode::ETransportBusy, true),
            TransportError::Permission(_) => (ErrorCode::EPermissionRequired, false),
            TransportError::Unsupported => (ErrorCode::EUnsupportedOption, false),
            TransportError::Io(_) => (ErrorCode::EInternal, false),
        };
        let msg = e.to_string();
        Error {
            code,
            message: msg,
            retryable,
            source: Some(Box::new(e)),
        }
    }
}

/// An open link to one printer.
#[async_trait::async_trait]
pub trait Transport: Send + Sync {
    /// Facts about the link.
    fn info(&self) -> &TransportInfo;
    /// Write all bytes or fail. Implementations chunk and pace internally.
    async fn write_all(&self, buf: &[u8]) -> Result<(), TransportError>;
    /// Read what is available within `timeout`; `Ok(0)` means timeout with no data.
    async fn read(&self, buf: &mut [u8], timeout: Duration) -> Result<usize, TransportError>;
    /// Reset the link (USB soft reset, reconnect).
    async fn soft_reset(&self) -> Result<(), TransportError>;
    /// Out-of-band status from the transport itself (USB `GET_PORT_STATUS`).
    async fn port_status(&self) -> Result<Option<PortStatus>, TransportError> {
        Ok(None)
    }
    /// Watch the link state.
    fn link_state(&self) -> tokio::sync::watch::Receiver<LinkState>;
    /// Close the link.
    async fn close(&self) -> Result<(), TransportError>;
}

/// Arrival or removal of a device.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum DeviceEvent {
    /// A device appeared.
    Added(DiscoveredDevice),
    /// A device went away.
    Removed(DeviceAddress),
}

/// Discovers and opens devices of one kind.
#[async_trait::async_trait]
pub trait TransportProvider: Send + Sync {
    /// Link kind.
    fn kind(&self) -> TransportKind;
    /// One discovery pass.
    async fn discover(&self, timeout: Duration) -> Result<Vec<DiscoveredDevice>, TransportError>;
    /// Arrivals and removals (hot-plug, BLE advertisements).
    fn watch(&self) -> futures_core::stream::BoxStream<'static, DeviceEvent>;
    /// Open a device.
    async fn open(
        &self,
        addr: &DeviceAddress,
        tuning: &TransportTuning,
    ) -> Result<Box<dyn Transport>, TransportError>;
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod device_ids_tests {
    use super::DeviceIds;

    #[test]
    fn json_without_the_usb_string_fields_still_deserializes() {
        let old = r#"{"usb_vid":1046,"usb_pid":20497,"ieee1284":null,"bt_name":null,
                      "ble_services":[],"serial":"00000000000"}"#;
        let ids: DeviceIds = serde_json::from_str(old).expect("old shape");
        assert_eq!(ids.usb_vid, Some(0x0416));
        assert_eq!(ids.usb_product, None);
        assert_eq!(ids.usb_manufacturer, None);
        assert_eq!(ids.usb_bcd_device, None);
    }

    #[test]
    fn the_usb_string_fields_round_trip() {
        let ids = DeviceIds {
            usb_vid: Some(0x0416),
            usb_pid: Some(0x5011),
            usb_product: Some("POS Label Printer".into()),
            usb_manufacturer: Some("Printer".into()),
            usb_bcd_device: Some(0x0200),
            ..Default::default()
        };
        let back: DeviceIds = serde_json::from_str(&serde_json::to_string(&ids).unwrap()).unwrap();
        assert_eq!(back, ids);
    }
}
