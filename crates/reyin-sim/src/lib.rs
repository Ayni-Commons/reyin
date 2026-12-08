//! Printer simulator for Reyin tests: a [`TransportProvider`](reyin_model::transport::TransportProvider)
//! whose devices emulate printers, reconstruct the printed raster, answer status queries
//! and inject faults.
//!
//! Nine protocol emulators, deterministic timing and fault injection, plus a standalone
//! TCP/PNG simulator.
//!
//! ```
//! # #[tokio::main(flavor = "current_thread")] async fn main() {
//! use reyin_model::transport::{DeviceAddress, TransportKind, TransportProvider};
//! use reyin_sim::{Emulator, SimDevice, SimProvider};
//!
//! let provider = SimProvider::new();
//! let dev = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "SN1");
//! provider.add(dev.clone());
//! let addr = DeviceAddress { kind: TransportKind::Sim, address: dev.address() };
//! let link = provider.open(&addr, &Default::default()).await.unwrap();
//! link.write_all(b"^XA^PW8^LL1^FO0,0^GFA,1,1,1,F0^FS^XZ").await.unwrap();
//! assert_eq!(&*dev.printed()[0].raster, &[0xF0]);
//! # }
//! ```
#![forbid(unsafe_code)]

pub mod brother;
mod catprinter;
mod cpcl;
mod device;
pub mod dump;
mod dymo;
mod engine;
mod epl;
mod escpos;
pub mod niimbot;
mod provider;
mod tspl;
pub mod zpl;

pub use device::{
    Fault, MAX_BUFFERED_FORMATS, MAX_BUFFERED_RASTER_BYTES, MAX_KEPT_PAGES, MAX_KEPT_RASTER_BYTES,
    MAX_TIMELINE_EVENTS, SimDevice, SimEvent, SimPage,
};
pub use engine::Emulator;
pub use provider::{SimProvider, SimTransport, WATCH_CAPACITY, WatchStream};
