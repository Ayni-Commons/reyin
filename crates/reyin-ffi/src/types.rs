//! Pointer-shaped opaque tokens. No allocation of these structures is exposed.
/// Opaque manager token; never dereference it or construct one yourself.
/// cbindgen:no-export
#[repr(C)]
pub struct ReyinManager {
    _private: u8,
}
/// Opaque printer token, invalidated when its parent manager is freed.
/// cbindgen:no-export
#[repr(C)]
pub struct ReyinPrinter {
    _private: u8,
}
/// Opaque job token, invalidated when its parent manager is freed.
/// cbindgen:no-export
#[repr(C)]
pub struct ReyinJob {
    _private: u8,
}

/// Callback JSON is borrowed for this invocation only. Userdata must remain valid
/// and permit worker-thread access until completion or manager quiescence.
pub type ReyinCallback =
    Option<unsafe extern "C" fn(*mut std::ffi::c_void, i32, *const std::ffi::c_char)>;
