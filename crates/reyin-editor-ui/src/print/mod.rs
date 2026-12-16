//! Print flow internals: the one-screen model, truthful result status, printer
//! discovery, the per-printer settings, the send path and the print queue.
//!
//! The Print screen composes these; the modules are deliberately free of
//! provider construction so they can be unit tested on the host.

// Looking for Bluetooth printers: the desktop app and the phone app.
#[cfg(any(feature = "desktop", kind_mobile))]
pub(crate) mod bluetooth_look;
#[cfg(feature = "desktop")]
pub(crate) mod calibrate;
pub(crate) mod discovery;
pub(crate) mod one;
pub(crate) mod options;
pub(crate) mod prefs;
pub(crate) mod queue_drawer;
pub(crate) mod realsize;
pub(crate) mod recovery;
pub(crate) mod send;
// The browser Print screen only: a print server has no printer list on the desktop.
#[cfg(not(feature = "desktop"))]
pub(crate) mod server_printer;
pub(crate) mod status;
pub(crate) mod wire;

// The web build's queue owner: the browser storage and sending ports of
// `reyin_editor_core::queue::WebQueue` (D2, P4). The desktop's owner is the core
// queue, reached through the host, so this module is not compiled there.
#[cfg(not(feature = "desktop"))]
pub(crate) mod web_queue;

#[cfg(feature = "desktop")]
mod legacy;

#[cfg(feature = "desktop")]
pub use legacy::PrintPanel;
