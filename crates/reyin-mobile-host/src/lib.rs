//! The native host of the Reyin mobile editor: the bridge between Rust and the Swift or Kotlin
//! code of the app.
//!
//! Rust is the program; native code is a set of services Rust calls. Every call starts in Rust
//! as a request (a number and a small JSON text) and the native side answers once with
//! [`reyin_host_complete`], on any thread. [`BridgeHost`] turns that into the
//! `reyin_target::NativeHost` operations the editor uses: the app's folders, the file picker, a
//! confirmation window and the system browser. [`BridgeBle`] does the same for Bluetooth LE: it
//! implements `reyin_transport_ble::HostBle` over the same request table.
//!
//! This is the only crate of the mobile app that may hold `unsafe` code (the C entry and the
//! vtable call); each block says why it is sound. Everything the native side returns is
//! untrusted and bounded: replies longer than [`MAX_REPLY_BYTES`] are refused.
//!
//! ```
//! assert_eq!(reyin_mobile_host::BRIDGE_VERSION, 1);
//! ```
#![deny(unsafe_code)]

mod ble;
mod bridge;
mod host;

pub use ble::{
    BridgeBle, MAX_ITEMS, MAX_LINKS, MAX_PAYLOAD, reyin_host_disconnected, reyin_host_notify,
};
pub use bridge::{
    BRIDGE_VERSION, DEADLINE, HostVtable, MAX_REPLY_BYTES, RequestKind, back, on_back,
    reyin_host_complete,
};
pub use host::BridgeHost;

#[cfg(target_os = "ios")]
#[allow(unsafe_code)]
mod ios;
#[cfg(target_os = "ios")]
pub use ios::swift_vtable;

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
pub use android::android_vtable;
