//! TCP (raw port 9100, "AppSocket/JetDirect") transport for Reyin.
//!
//! Network label printers accept the raw printer language on TCP port 9100. This crate
//! implements [`TransportProvider`](reyin_model::transport::TransportProvider) and
//! [`Transport`](reyin_model::transport::Transport) for such devices: addresses are
//! manual (`tcp:host` or `tcp:host:port`, IPv6 hosts in brackets), writes are chunked,
//! and a printer-initiated socket close is recovered by a transparent reconnect on the
//! next write. With the `discovery` feature, `TcpProvider::discover` also browses
//! mDNS for `_pdl-datastream._tcp` and `_printer._tcp` services (RFC 6762/6763; see
//! `docs/standards/dns-sd-mdns.md`).
//!
//! # Channel exposure (class P)
//!
//! Raw port 9100 has no authentication, no encryption and no integrity. Anyone on the
//! network path can read every label (names, addresses, order numbers, key material on
//! key labels) and alter the job, and anyone who can reach the port can print, flood the
//! printer or read its status. This is a recorded exception of the channel policy, not
//! something this crate mitigates: use a dedicated network segment. The connect step
//! does limit where a connection can go: it connects only to local addresses (private,
//! link-local, and loopback on a printer port), never to a public one.
//!
//! ```no_run
//! use std::time::Duration;
//! use reyin_model::transport::{DeviceAddress, TransportKind, TransportProvider};
//! use reyin_transport_tcp::TcpProvider;
//!
//! # async fn example() -> Result<(), reyin_model::transport::TransportError> {
//! let provider = TcpProvider::new();
//! let address = DeviceAddress {
//!     kind: TransportKind::Tcp,
//!     address: "127.0.0.1:9100".into(),
//! };
//! let link = provider.open(&address, &Default::default()).await?;
//! link.write_all(b"~HS").await?; // ZPL status request, for example
//! let mut reply = [0u8; 1024];
//! let count = link.read(&mut reply, Duration::from_secs(2)).await?;
//! println!("{} status bytes", count);
//! # Ok(())
//! # }
//! ```
#![forbid(unsafe_code)]

use std::time::Duration;

mod address;
mod backend;
mod core;
mod provider;
mod transport;

#[cfg(feature = "discovery")]
mod discovery;

pub use provider::TcpProvider;
pub use transport::TcpTransport;

/// Default port for raw printer-language TCP services (AppSocket/JetDirect).
pub const DEFAULT_PORT: u16 = 9100;

/// Default bytes per write; [`reyin_model::device::TransportTuning::chunk_bytes`] overrides it.
pub const DEFAULT_CHUNK_BYTES: usize = 64 * 1024;

/// How long `TcpProvider::open` and transparent reconnects wait for a TCP connect.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// TCP keepalive time configured on every connection.
pub const KEEPALIVE: Duration = Duration::from_secs(30);
