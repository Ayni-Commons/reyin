//! The iOS native host: the Swift library built from `packaging/ios/ReyinHost/` (see `build.rs`).

use std::ffi::c_void;

use crate::HostVtable;

unsafe extern "C" {
    fn reyin_host_version() -> u32;
    fn reyin_host_request(host: *mut c_void, id: u64, json: *const u8, len: usize);
}

/// The vtable of the Swift host.
#[must_use]
pub fn swift_vtable() -> HostVtable {
    // SAFETY: the Swift library is linked into the app and `reyin_host_version` takes no
    // arguments and has no side effects.
    #[allow(unsafe_code)]
    let version = unsafe { reyin_host_version() };
    HostVtable {
        version,
        host: std::ptr::null_mut(),
        request: reyin_host_request,
    }
}
