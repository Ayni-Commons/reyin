//! USB printer-class and vendor-bulk transport for Reyin.
//!
//! Discovery accepts printer-class protocols 1–3 and the catalog vendor IDs documented in
//! the crate specification. Addresses containing a serial remain stable when the printer moves
//! between ports; serial-less addresses instead identify the physical bus and port chain.
//!
//! ```no_run
//! use std::time::Duration;
//! use reyin_model::transport::TransportProvider;
//! use reyin_transport_usb::UsbProvider;
//!
//! # async fn example() -> Result<(), reyin_model::transport::TransportError> {
//! let provider = UsbProvider::new();
//! let printers = provider.discover(Duration::from_secs(5)).await?;
//! for printer in printers {
//!     println!("{}", printer.address.address);
//! }
//! # Ok(())
//! # }
//! ```
#![deny(unsafe_code)]

#[cfg(any(target_os = "linux", target_os = "macos", windows, test))]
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
#[cfg(any(target_os = "linux", target_os = "macos", windows, test))]
mod discovery;
mod ieee1284;
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    windows,
    all(feature = "android", target_os = "android")
))]
mod nusb_backend;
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

pub use ieee1284::{ieee1284_field, parse_ieee1284};
pub use provider::UsbProvider;
#[cfg(any(
    target_os = "linux",
    target_os = "macos",
    windows,
    all(feature = "android", target_os = "android")
))]
pub use transport::UsbTransport;

/// Instructions for switching a Windows printer from `usbprint.sys` to WinUSB.
///
/// The `USBPRINT` fallback remains write-only. Changing drivers is optional and should only be
/// done for a printer that does not need to remain available to the Windows print spooler.
pub const WINUSB_HELP: &str = "WinUSB enables bidirectional USB access through nusb.\n\
1. Keep USBPRINT if other Windows applications must print through the spooler.\n\
2. Otherwise, open Zadig, select the printer interface (not a composite parent), and choose Options > List All Devices.\n\
3. Select WinUSB and click Replace Driver, then reconnect the printer.\n\
The planned `reyin usb winusb-help` CLI command displays this same guidance. Reverting to usbprint.sys restores the spooler driver.";
