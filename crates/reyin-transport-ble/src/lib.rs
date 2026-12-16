//! Bluetooth Low Energy transport for Reyin.
//!
//! Discovers and talks to BLE label printers (Niimbot, Phomemo, cat printers, ESC/POS and
//! TSPL BLE printers) through a GATT "transparent UART" or vendor service. Known service
//! UUIDs and characteristics live in the `reyin-profiles` embedded
//! `profiles/ble-services.toml` table, not in code; unknown
//! printers are auto-detected by their GATT table shape (exactly one write-capable and
//! one notify-capable characteristic in a non-standard service).
//!
//! On Linux, macOS and Windows the default backend is `btleplug`. Android and iOS apps
//! provide a [`HostBackend`] that forwards to the host app's BLE stack. All backends share
//! the same core: writes split into ATT-sized chunks paced per the profile, notifications
//! buffered in a bounded 64 KiB ring, and soft reset by resubscribe-or-reconnect.
//!
//! ```no_run
//! # #[cfg(any(target_os = "linux", target_os = "macos", windows))]
//! # async fn example() -> Result<(), reyin_model::transport::TransportError> {
//! use std::time::Duration;
//! use reyin_model::transport::TransportProvider;
//!
//! let provider = reyin_transport_ble::BleProvider::new();
//! let printers = provider.discover(Duration::from_secs(5)).await?;
//! for printer in printers {
//!     println!("{} ({} dBm)", printer.address.address, printer.rssi.unwrap_or(0));
//! }
//! # Ok(())
//! # }
//! ```
#![forbid(unsafe_code)]

mod backend;
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
mod btleplug_backend;
mod core;
mod host;
#[cfg(feature = "host-codec")]
pub mod host_codec;
mod mock;
mod provider;
mod services;
mod transport;

pub use backend::{
    BleBackend, BleConnection, DiscoveredPeripheral, GattCharacteristic, GattProperties,
    GattService, PeripheralEvent, WriteKind,
};
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub use btleplug_backend::BtleplugBackend;
pub use host::{HostBackend, HostBle, HostConnection};
pub use mock::{MockBackend, MockDeviceSpec, RecordedWrite};
pub use provider::BleProvider;
pub use transport::BleTransport;
