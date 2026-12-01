//! Bluetooth Classic (SPP/RFCOMM) transport for Reyin.
//!
//! Talks to printers that expose the Serial Port Profile (Zebra mobile and
//! desktop printers, Brother QL/PT with Bluetooth, most receipt printers).
//! Pairing is the operating system's job; the provider lists paired devices,
//! resolves the RFCOMM channel through SDP and opens a byte-stream link.
//! Writes are chunked to 512–990 bytes with optional per-chunk pacing from
//! [`reyin_model::device::TransportTuning`].
//!
//! Platform support: Linux (`bluer`), macOS (IOBluetooth), Windows (Winsock
//! `AF_BTH`) and Android (socket fd registered by the Kotlin side). iOS is
//! not supported: SPP there is MFi-only, so discovery returns no devices and
//! opening returns [`reyin_model::transport::TransportError::Unsupported`].
//!
//! ```no_run
//! use std::time::Duration;
//! use reyin_model::transport::TransportProvider;
//! use reyin_transport_bt_classic::BtClassicProvider;
//!
//! # async fn example() -> Result<(), reyin_model::transport::TransportError> {
//! let provider = BtClassicProvider::new();
//! let printers = provider.discover(Duration::from_secs(10)).await?;
//! for printer in printers {
//!     println!("{}", printer.address.address);
//! }
//! # Ok(())
//! # }
//! ```
#![deny(unsafe_code)]

#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    windows,
    all(feature = "android", target_os = "android"),
    test
))]
mod address;
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    windows,
    all(feature = "android", target_os = "android"),
    test
))]
mod backend;
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    windows,
    all(feature = "android", target_os = "android"),
    test
))]
mod core;
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    windows,
    all(feature = "android", target_os = "android"),
    test
))]
mod discovery;
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    windows,
    all(feature = "android", target_os = "android"),
    test
))]
mod sdp;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
mod provider;
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    windows,
    all(feature = "android", target_os = "android")
))]
mod transport;
#[cfg(windows)]
mod windows;

#[cfg(all(feature = "android", target_os = "android"))]
mod android;

#[cfg(all(feature = "android", target_os = "android"))]
use android as platform;
#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(windows)]
use windows as platform;

pub use provider::BtClassicProvider;
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    windows,
    all(feature = "android", target_os = "android")
))]
pub use transport::BtClassicTransport;
