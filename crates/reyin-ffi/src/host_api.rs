//! Host BLE vtable registration and host-to-library completion injection.
//! Every export exists in every build; without the host-ble feature the calls
//! return E_UNSUPPORTED so the committed header stays feature-independent.
#[cfg(feature = "host-ble")]
use crate::{
    budget::Budget,
    host_bridge::{Bridge, HostUserdata, Received, Vtable},
    input,
};
use crate::{status, types::ReyinManager};
use reyin_model::{Error, ErrorCode};
use std::ffi::{c_char, c_void};
#[cfg(feature = "host-ble")]
use std::mem;
#[cfg(feature = "host-ble")]
use std::sync::Arc;

/// Host vtable version accepted by this ABI.
pub const REYIN_BLE_HOST_VTABLE_VERSION: u32 = 1;

/// Versioned host BLE vtable. The request function must return promptly and
/// must never wait, directly or through helper threads, for a blocking call.
#[derive(Clone, Copy)]
#[repr(C)]
pub struct ReyinBleHostVTable {
    /// Must equal REYIN_BLE_HOST_VTABLE_VERSION.
    pub abi_version: u32,
    /// Size of this structure; larger compatible tails are ignored.
    pub struct_size: usize,
    /// Dispatch one request; envelope id zero means a completion-free cancel.
    pub request: Option<unsafe extern "C" fn(*mut c_void, u64, *const c_char, usize)>,
}

fn invalid() -> Error {
    Error::new(ErrorCode::EInvalidDocument, "invalid FFI host argument")
}
fn unsupported() -> Error {
    Error::unsupported("FFI host BLE mode")
}
#[cfg(feature = "host-ble")]
fn blocked() -> Error {
    Error::retryable(
        ErrorCode::ETransportBusy,
        "FFI host dispatch cannot call this API",
    )
}
#[cfg(feature = "host-ble")]
fn bridge(token: *mut ReyinManager) -> Result<Arc<Bridge>, Error> {
    // During free the public entry is already invalidated; the parked bridge
    // keeps accepting existing completions and teardown disconnects.
    if let Some(bridge) = crate::host_parking::get(token.addr()) {
        return Ok(bridge);
    }
    let manager = match crate::ops::host_manager(token) {
        Ok(manager) => manager,
        Err(error) => {
            // Free may have parked the bridge after our first lookup and before
            // it removed the registry entry; retry the parked map after the
            // registry lock is released so a valid completion is not lost.
            return match crate::host_parking::get(token.addr()) {
                Some(bridge) => Ok(bridge),
                None => Err(error),
            };
        }
    };
    if let Some(bridge) = manager.host_bridge() {
        return Ok(bridge);
    }
    crate::host_parking::get(token.addr()).ok_or_else(unsupported)
}
#[cfg(feature = "host-ble")]
fn closing(token: *mut ReyinManager) -> bool {
    crate::host_parking::get(token.addr()).is_some()
}
#[cfg(feature = "host-ble")]
fn copied(pointer: *const c_char, len: usize, budget: &Budget) -> Result<input::Input, Error> {
    if len > crate::host_codec::MAX_INPUT {
        return Err(Error::new(
            ErrorCode::EDocumentTooLarge,
            "FFI host input exceeds limit",
        ));
    }
    // SAFETY: the caller supplies a readable range of len bytes (zero length
    // may use null) under the documented C memory preconditions.
    unsafe { input::copy_bytes(pointer.cast(), len, crate::host_codec::MAX_INPUT, budget) }
}

/// Register the host BLE vtable once; the vtable is copied before return.
/// # Safety
/// The vtable pointer must be readable and aligned for the call; host is
/// caller-owned and must remain valid until manager free is quiescent.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_ble_host_register(
    manager: *mut ReyinManager,
    vtable: *const ReyinBleHostVTable,
    host: *mut c_void,
) -> i32 {
    status::boundary(|| {
        #[cfg(feature = "host-ble")]
        {
            if crate::host_guard::active() || closing(manager) {
                return Err(blocked());
            }
            let bridge = bridge(manager)?;
            if vtable.is_null() || !vtable.is_aligned() {
                return Err(invalid());
            }
            // Read only the documented prefix scalars before claiming the full
            // structure: a short caller struct must be rejected without forming
            // a reference to memory it does not contain.
            // SAFETY: the two leading fields are part of every accepted vtable
            // prefix; unaligned reads avoid assuming their offsets are aligned.
            let abi_version =
                unsafe { std::ptr::read_unaligned(std::ptr::addr_of!((*vtable).abi_version)) };
            let struct_size =
                unsafe { std::ptr::read_unaligned(std::ptr::addr_of!((*vtable).struct_size)) };
            if abi_version != REYIN_BLE_HOST_VTABLE_VERSION
                || struct_size < mem::size_of::<ReyinBleHostVTable>()
            {
                return Err(invalid());
            }
            // SAFETY: the caller's struct_size now claims at least the full
            // structure, so the request field is readable.
            let request =
                unsafe { std::ptr::read_unaligned(std::ptr::addr_of!((*vtable).request)) };
            let Some(request) = request else {
                return Err(invalid());
            };
            bridge.register(Vtable {
                request,
                host: HostUserdata::new(host),
            })
        }
        #[cfg(not(feature = "host-ble"))]
        {
            let _ = (manager, vtable, host);
            Err(unsupported())
        }
    })
}

/// Deliver exactly one native completion for a pending host request.
/// # Safety
/// When status_code is zero, json must be readable for len bytes; zero length
/// may use null. The buffer is copied before return.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_ble_host_complete(
    manager: *mut ReyinManager,
    request_id: u64,
    status_code: i32,
    json: *const c_char,
    len: usize,
) -> i32 {
    status::boundary(|| {
        #[cfg(feature = "host-ble")]
        {
            if request_id == 0 {
                return Err(invalid());
            }
            let bridge = bridge(manager)?;
            if status_code == 0 {
                let input = copied(json, len, &bridge.budget())?;
                let received = Received::admit(input.bytes(), &bridge.budget())?;
                bridge.complete(request_id, status_code, Some(received))
            } else {
                bridge.complete(request_id, status_code, None)
            }
        }
        #[cfg(not(feature = "host-ble"))]
        {
            let _ = (manager, request_id, status_code, json, len);
            Err(unsupported())
        }
    })
}

/// Inject one notification for a live connection; zero length is a no-op.
/// # Safety
/// data must be readable for len bytes when nonempty; it is copied before return.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_ble_host_on_notify(
    manager: *mut ReyinManager,
    connection: u64,
    data: *const u8,
    len: usize,
) -> i32 {
    status::boundary(|| {
        #[cfg(feature = "host-ble")]
        {
            if closing(manager) {
                return Err(Error::new(
                    ErrorCode::ETransportGone,
                    "FFI host manager is closing",
                ));
            }
            let bridge = bridge(manager)?;
            let input = copied(data.cast(), len, &bridge.budget())?;
            bridge.notify(connection, input.bytes())
        }
        #[cfg(not(feature = "host-ble"))]
        {
            let _ = (manager, connection, data, len);
            Err(unsupported())
        }
    })
}

/// Inject the link-down event for a connection generation.
#[unsafe(no_mangle)]
pub extern "C" fn reyin_ble_host_on_disconnect(manager: *mut ReyinManager, connection: u64) -> i32 {
    status::boundary(|| {
        #[cfg(feature = "host-ble")]
        {
            let bridge = bridge(manager)?;
            bridge.disconnected(connection)
        }
        #[cfg(not(feature = "host-ble"))]
        {
            let _ = (manager, connection);
            Err(unsupported())
        }
    })
}

#[cfg(all(test, feature = "host-ble"))]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::types::ReyinManager;
    use std::{
        ffi::c_void,
        sync::atomic::{AtomicI32, AtomicPtr, Ordering},
    };

    static MANAGER: AtomicPtr<ReyinManager> = AtomicPtr::new(std::ptr::null_mut());
    static REGISTER_FROM_DISPATCH: AtomicI32 = AtomicI32::new(-1);
    static FREE_FROM_DISPATCH: AtomicI32 = AtomicI32::new(-1);

    unsafe extern "C" fn request(_host: *mut c_void, id: u64, _json: *const c_char, _len: usize) {
        if id == 0 {
            return;
        }
        let manager = MANAGER.load(Ordering::Acquire);
        if manager.is_null() {
            return;
        }
        REGISTER_FROM_DISPATCH.store(
            unsafe { reyin_ble_host_register(manager, std::ptr::null(), std::ptr::null_mut()) },
            Ordering::SeqCst,
        );
        FREE_FROM_DISPATCH.store(crate::ops::reyin_manager_free(manager), Ordering::SeqCst);
        let reply =
            br#"[{"id":"aa","name":"QL","services":["6e400001-b5a3-f393-e0a9-e50e24dcca9e"]}]"#;
        let _ =
            unsafe { reyin_ble_host_complete(manager, id, 0, reply.as_ptr().cast(), reply.len()) };
    }

    #[test]
    fn host_mode_scan_roundtrip_and_dispatch_allowlist() {
        let _lock = crate::ABI_TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = tempfile::tempdir().unwrap();
        let config = format!(
            r#"{{"data_dir":"{}","mode":"host-ble"}}"#,
            dir.path().display()
        );
        let mut manager: *mut ReyinManager = std::ptr::null_mut();
        let code = unsafe {
            crate::ops::reyin_manager_new_n(config.as_ptr().cast(), config.len(), &mut manager)
        };
        assert_eq!(code, 0, "host mode manager creation");
        assert!(!manager.is_null());

        let good = ReyinBleHostVTable {
            abi_version: REYIN_BLE_HOST_VTABLE_VERSION,
            struct_size: mem::size_of::<ReyinBleHostVTable>(),
            request: Some(request),
        };
        let mut bad = good;
        bad.abi_version = u32::MAX;
        let bridge = crate::ops::host_manager(manager)
            .unwrap()
            .host_bridge()
            .unwrap();
        crate::host_parking::park(manager.addr(), bridge.clone());
        assert_eq!(
            unsafe { reyin_ble_host_register(manager, &good, std::ptr::null_mut()) },
            9,
            "registration during free is rejected"
        );
        let fake = std::ptr::without_provenance_mut::<ReyinManager>(usize::MAX - 1);
        crate::host_parking::park(usize::MAX - 1, bridge);
        assert_eq!(
            reyin_ble_host_on_disconnect(fake, 999),
            8,
            "a parked bridge still routes host events"
        );
        crate::host_parking::unpark(usize::MAX - 1);
        assert_eq!(reyin_ble_host_on_disconnect(fake, 999), 14);
        crate::host_parking::unpark(manager.addr());

        assert_eq!(
            unsafe { reyin_ble_host_register(manager, &bad, std::ptr::null_mut()) },
            14
        );
        assert_eq!(
            unsafe { reyin_ble_host_register(manager, std::ptr::null(), std::ptr::null_mut()) },
            14
        );
        assert_eq!(
            unsafe { reyin_ble_host_register(manager, &good, std::ptr::null_mut()) },
            0
        );
        assert_eq!(
            unsafe { reyin_ble_host_register(manager, &good, std::ptr::null_mut()) },
            9
        );
        let empty = b"{}";
        assert_eq!(
            unsafe { reyin_ble_host_complete(manager, 999, 0, empty.as_ptr().cast(), empty.len()) },
            14
        );
        assert_eq!(
            unsafe { reyin_ble_host_on_notify(manager, 999, empty.as_ptr(), 0) },
            8
        );
        assert_eq!(reyin_ble_host_on_disconnect(manager, 999), 8);

        MANAGER.store(manager, Ordering::Release);
        let mut out: *mut c_char = std::ptr::null_mut();
        let code = unsafe { crate::ops::reyin_manager_discover_sync(manager, 1000, &mut out) };
        MANAGER.store(std::ptr::null_mut(), Ordering::Release);
        assert_eq!(code, 0, "host scan through the provider");
        assert!(!out.is_null());
        assert_eq!(crate::reyin_string_free(out), 0);
        assert_eq!(REGISTER_FROM_DISPATCH.load(Ordering::SeqCst), 9);
        assert_eq!(FREE_FROM_DISPATCH.load(Ordering::SeqCst), 9);
        assert_eq!(crate::ops::reyin_manager_free(manager), 0);
    }
}
