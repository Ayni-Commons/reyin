//! C ABI for Reyin.
//!
#![deny(unsafe_code)]

// Pure boundary helpers also build without the runtime for supported Miri checks.
#[allow(dead_code)]
mod budget;
#[allow(dead_code)]
mod registry;
#[allow(dead_code)]
mod strings;

#[allow(unsafe_code)]
mod api;
mod status;
pub use api::{reyin_abi_version, reyin_last_error_json, reyin_string_free};
#[allow(dead_code)]
mod executor;
#[allow(unsafe_code, dead_code)]
mod input;
#[allow(dead_code)] // wired into submission.rs in the next slice
mod label_admission;

#[allow(dead_code)]
mod callback;
#[cfg(feature = "runtime")]
#[allow(dead_code)]
mod runtime;
#[cfg(feature = "runtime")]
mod submission;

#[allow(dead_code)]
mod query;
#[allow(dead_code)]
mod wire;

mod types;
pub use types::{ReyinCallback, ReyinJob, ReyinManager, ReyinPrinter};
#[allow(dead_code)]
mod completion;
#[allow(unsafe_code, dead_code)]
mod host_api;
#[cfg(feature = "host-ble")]
#[allow(dead_code)]
mod host_ble;
#[cfg(feature = "host-ble")]
#[allow(unsafe_code, dead_code)]
mod host_bridge;
#[cfg(feature = "host-ble")]
#[allow(dead_code)]
mod host_codec;
#[cfg(feature = "host-ble")]
#[allow(dead_code)]
mod host_connections;
#[allow(dead_code)]
mod host_guard;
#[allow(dead_code)]
mod host_invocation;
#[cfg(feature = "host-ble")]
#[allow(dead_code)]
mod host_parking;
#[allow(dead_code)]
mod host_pending;
#[allow(unsafe_code)]
mod ops;
#[allow(dead_code)]
mod subscription;
pub use host_api::*;
pub use ops::*;

/// Hidden hostile-input harness for the host reply codec. Not part of the ABI.
#[cfg(feature = "host-ble")]
#[doc(hidden)]
pub fn fuzz_host_reply(data: &[u8]) {
    use crate::budget::{Budget, Counter};
    let budget = Budget::new(Counter::new(1 << 20), 1 << 20);
    let _ = crate::host_codec::parse_scan(data, &budget);
    let _ = crate::host_codec::parse_discover(data, &budget);
    let _ = crate::host_codec::parse_mtu(data, &budget);
    let _ = crate::host_codec::parse_read(data, &budget);
    let _ = crate::host_codec::parse_empty(data, &budget);
}

/// Hidden hostile-input harness for structured-label admission. Not part of the ABI.
#[doc(hidden)]
pub fn fuzz_label_descriptor(data: &[u8]) {
    use crate::budget::{Budget, Counter};
    let budget = Budget::new(Counter::new(1 << 30), 1 << 30);
    let _ = crate::label_admission::admit(data, &budget);
}

#[cfg(test)]
pub(crate) static ABI_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
