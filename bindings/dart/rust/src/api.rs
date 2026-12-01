//! The exported C ABI used by the Dart package.
//!
//! Shape: an opaque \`uint64\` manager token, JSON method names/arguments, one Dart
//! callback per manager and owned output strings. Handles are registry tokens, never
//! pointers: they are looked up, never dereferenced. Every pointer argument has a
//! documented readable range that is copied before return.
//!
//! Status convention for exported functions: 0 success, 1 failure (details in
//! \`reyin_dart_last_error_json\`). Async calls are admitted or rejected immediately;
//! an admitted call delivers exactly one callback. Errors inside a callback are a
//! JSON \`{"code","message","retryable"}\` object with status 1.

use std::collections::HashSet;
use std::ffi::{CString, c_char};
use std::sync::{LazyLock, Mutex, PoisonError};

use serde_json::Value;

use crate::bridge::{self, CALLBACK_RESULT, DartCallback};
use crate::dispatch;
use crate::error::{GlueError, GlueResult};
use crate::wire;

const MAX_METHOD_BYTES: usize = 128;
/// Argument JSON cap: large enough for a 64 MiB document plus base64 overhead.
const MAX_ARGS_BYTES: usize = 96 * 1024 * 1024;
/// Manager config cap.
const MAX_CONFIG_BYTES: usize = 64 * 1024;
/// Host reply JSON cap.
const MAX_HOST_REPLY_BYTES: usize = 64 * 1024;
const MAX_KEYSTORE_SECRET: usize = 4096;

thread_local! {
    /// Borrowed error JSON for the last failure on this thread.
    static LAST_ERROR: std::cell::RefCell<CString> = std::cell::RefCell::new(
        CString::new("{\"code\":\"E_INTERNAL\",\"message\":\"no error\",\"retryable\":false}")
            .unwrap_or_default(),
    );
}

static OUTPUTS: LazyLock<Mutex<HashSet<usize>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

fn set_last_error(error: &GlueError) {
    if let Ok(text) = CString::new(error.to_json().to_string()) {
        LAST_ERROR.with(|slot| *slot.borrow_mut() = text);
    }
}

fn fail(error: GlueError) -> i32 {
    set_last_error(&error);
    1
}

fn guard(body: impl FnOnce() -> i32) -> i32 {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(body)) {
        Ok(status) => status,
        Err(_) => fail(GlueError::internal("panic was contained at the boundary")),
    }
}

/// Allocate callback JSON owned by the Dart receiver (freed with string_free).
pub(crate) fn callback_payload(text: &str) -> *mut c_char {
    match CString::new(text) {
        Ok(text) => {
            let pointer = text.into_raw();
            OUTPUTS
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(pointer as usize);
            pointer
        }
        Err(_) => std::ptr::null_mut(),
    }
}

fn allocate_output(text: &str) -> Result<*mut c_char, GlueError> {
    let text =
        CString::new(text).map_err(|_| GlueError::internal("output string contains a NUL byte"))?;
    let pointer = text.into_raw();
    OUTPUTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(pointer as usize);
    Ok(pointer)
}

/// SAFETY: the pointer must point to at least \`len\` readable bytes when non-null.
unsafe fn text_argument(
    pointer: *const c_char,
    len: usize,
    what: &str,
    limit: usize,
) -> GlueResult<String> {
    if len == 0 {
        return Ok(String::new());
    }
    if pointer.is_null() {
        return Err(GlueError::invalid(what));
    }
    if len > limit {
        return Err(GlueError::new(
            "E_DOCUMENT_TOO_LARGE",
            "text argument exceeds its limit",
        ));
    }
    // SAFETY: the caller guarantees the range is readable; copy before return.
    let bytes = unsafe { std::slice::from_raw_parts(pointer.cast::<u8>(), len) };
    let text = std::str::from_utf8(bytes).map_err(|_| GlueError::invalid(what))?;
    if text.contains('\0') {
        return Err(GlueError::invalid(what));
    }
    Ok(text.to_string())
}

/// SAFETY: the pointer must point to at least \`len\` readable bytes when non-null.
unsafe fn bytes_argument(
    pointer: *const u8,
    len: usize,
    limit: usize,
    what: &str,
) -> GlueResult<Vec<u8>> {
    if len == 0 {
        return Ok(Vec::new());
    }
    if pointer.is_null() {
        return Err(GlueError::invalid(what));
    }
    if len > limit {
        return Err(GlueError::new(
            "E_DOCUMENT_TOO_LARGE",
            "byte argument exceeds its limit",
        ));
    }
    // SAFETY: the caller guarantees the range is readable; copy before return.
    Ok(unsafe { std::slice::from_raw_parts(pointer, len) }.to_vec())
}

fn method_argument(text: &str) -> GlueResult<String> {
    if text.is_empty()
        || text.len() > MAX_METHOD_BYTES
        || !text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return Err(GlueError::invalid("method name"));
    }
    Ok(text.to_string())
}

fn parse_arguments(text: &str) -> GlueResult<serde_json::Map<String, Value>> {
    if text.is_empty() {
        return Ok(serde_json::Map::new());
    }
    if text.len() > MAX_ARGS_BYTES {
        return Err(GlueError::new(
            "E_DOCUMENT_TOO_LARGE",
            "arguments exceed their limit",
        ));
    }
    let value: Value =
        serde_json::from_str(text).map_err(|_| GlueError::invalid("arguments JSON"))?;
    wire::arguments(Some(value))
}

fn wire_result(result: GlueResult<Value>) -> (i32, String) {
    match result {
        Ok(value) => (0, value.to_string()),
        Err(error) => (1, error.to_json().to_string()),
    }
}

/// ABI version as \`major << 16 | minor\`.
#[unsafe(no_mangle)]
pub extern "C" fn reyin_dart_abi_version() -> u32 {
    crate::abi_version()
}

/// Borrowed error JSON for this thread, valid until its next error mutation.
#[unsafe(no_mangle)]
pub extern "C" fn reyin_dart_last_error_json() -> *const c_char {
    LAST_ERROR.with(|slot| slot.borrow().as_ptr())
}

/// Release an owned output string exactly once. Unknown or null pointers return 1.
///
/// # Safety
/// \`pointer\` must be a value previously returned by this library and not freed yet;
/// it is checked against the allocation registry and never dereferenced on a miss.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_dart_string_free(pointer: *mut c_char) -> i32 {
    if pointer.is_null() {
        return fail(GlueError::invalid("output string"));
    }
    let known = OUTPUTS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&(pointer as usize));
    if !known {
        return fail(GlueError::invalid("output string"));
    }
    // SAFETY: the pointer is in the registry, so it came from CString::into_raw in
    // this library and has not been freed; free exactly once.
    unsafe {
        drop(CString::from_raw(pointer));
    }
    0
}

/// Construct a manager from config JSON and register the Dart callback.
///
/// # Safety
/// \`config\` must be readable for \`len\` bytes; \`out\` must be aligned writable
/// storage for one \`uint64_t\`; \`callback\` must remain a valid C function for the
/// manager lifetime.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_dart_manager_new(
    config: *const c_char,
    len: usize,
    callback: Option<DartCallback>,
    out: *mut u64,
) -> i32 {
    guard(|| unsafe {
        if out.is_null() {
            return fail(GlueError::invalid("manager output"));
        }
        let Some(callback) = callback else {
            return fail(GlueError::invalid("Dart callback"));
        };
        let config = match text_argument(config, len, "config JSON", MAX_CONFIG_BYTES) {
            Ok(config) => config,
            Err(error) => return fail(error),
        };
        match bridge::create(callback, &config) {
            Ok(state) => {
                out.write(state.id as u64);
                0
            }
            Err(error) => fail(error),
        }
    })
}

/// Invalidate a manager token and join its cleanup.
#[unsafe(no_mangle)]
pub extern "C" fn reyin_dart_manager_free(manager: u64) -> i32 {
    guard(|| {
        let Ok(id) = i32::try_from(manager) else {
            return fail(GlueError::invalid("manager handle"));
        };
        let state = match bridge::lookup(id) {
            Ok(state) => state,
            Err(error) => return fail(error),
        };
        if let Err(error) = state.begin_free() {
            return fail(error);
        }
        state.finish_free();
        bridge::unregister(id);
        0
    })
}

/// Admit one asynchronous call; exactly one callback follows.
///
/// # Safety
/// \`method\` and \`args\` must be readable for their lengths until the call returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_dart_call(
    manager: u64,
    method: *const c_char,
    method_len: usize,
    args: *const c_char,
    args_len: usize,
    request_id: u64,
) -> i32 {
    guard(|| unsafe {
        let Ok(id) = i32::try_from(manager) else {
            return fail(GlueError::invalid("manager handle"));
        };
        let state = match bridge::lookup(id) {
            Ok(state) => state,
            Err(error) => return fail(error),
        };
        let method = match text_argument(method, method_len, "method name", MAX_METHOD_BYTES) {
            Ok(method) => method,
            Err(error) => return fail(error),
        };
        let method = match method_argument(&method) {
            Ok(method) => method,
            Err(error) => return fail(error),
        };
        let args = match text_argument(args, args_len, "arguments JSON", MAX_ARGS_BYTES) {
            Ok(args) => args,
            Err(error) => return fail(error),
        };
        let args = match parse_arguments(&args) {
            Ok(args) => args,
            Err(error) => return fail(error),
        };
        let in_flight = match state.begin_call() {
            Ok(guard) => guard,
            Err(error) => return fail(error),
        };
        let call_state = std::sync::Arc::clone(&state);
        state.spawn(async move {
            let _in_flight = in_flight;
            let result = dispatch::call_async(&call_state, &method, &args).await;
            let (status, json) = wire_result(result);
            call_state.emit(CALLBACK_RESULT, request_id, status, &json);
        });
        0
    })
}

/// Run one non-blocking call and return its owned result JSON.
///
/// # Safety
/// Text arguments must be readable for their lengths; \`out\` must be writable
/// storage for one pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_dart_call_sync(
    manager: u64,
    method: *const c_char,
    method_len: usize,
    args: *const c_char,
    args_len: usize,
    out: *mut *mut c_char,
) -> i32 {
    guard(|| unsafe {
        if out.is_null() {
            return fail(GlueError::invalid("result output"));
        }
        out.write(std::ptr::null_mut());
        let Ok(id) = i32::try_from(manager) else {
            return fail(GlueError::invalid("manager handle"));
        };
        let state = match bridge::lookup(id) {
            Ok(state) => state,
            Err(error) => return fail(error),
        };
        let method = match text_argument(method, method_len, "method name", MAX_METHOD_BYTES) {
            Ok(method) => method,
            Err(error) => return fail(error),
        };
        let method = match method_argument(&method) {
            Ok(method) => method,
            Err(error) => return fail(error),
        };
        let args = match text_argument(args, args_len, "arguments JSON", MAX_ARGS_BYTES) {
            Ok(args) => args,
            Err(error) => return fail(error),
        };
        let args = match parse_arguments(&args) {
            Ok(args) => args,
            Err(error) => return fail(error),
        };
        let in_flight = match state.begin_call() {
            Ok(guard) => guard,
            Err(error) => return fail(error),
        };
        let result = dispatch::call_sync(&state, &method, &args);
        drop(in_flight);
        match result {
            Ok(value) => match allocate_output(&value.to_string()) {
                Ok(pointer) => {
                    out.write(pointer);
                    0
                }
                Err(error) => fail(error),
            },
            Err(error) => fail(error),
        }
    })
}

/// Events are forwarded from manager creation; this is kept for API symmetry.
#[unsafe(no_mangle)]
pub extern "C" fn reyin_dart_subscribe(manager: u64) -> i32 {
    guard(|| {
        let Ok(id) = i32::try_from(manager) else {
            return fail(GlueError::invalid("manager handle"));
        };
        match bridge::lookup(id) {
            Ok(_) => 0,
            Err(error) => fail(error),
        }
    })
}

/// Stop forwarding events for a manager.
#[unsafe(no_mangle)]
pub extern "C" fn reyin_dart_unsubscribe(manager: u64) -> i32 {
    guard(|| {
        let Ok(id) = i32::try_from(manager) else {
            return fail(GlueError::invalid("manager handle"));
        };
        match bridge::lookup(id) {
            Ok(_) => 0,
            Err(error) => fail(error),
        }
    })
}

/// Complete a pending host request (BLE or DNS-SD).
///
/// # Safety
/// \`json\` must be readable for \`len\` bytes until the call returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_dart_ble_complete(
    manager: u64,
    request_id: u64,
    status: i32,
    json: *const c_char,
    len: usize,
) -> i32 {
    guard(|| unsafe {
        let Ok(id) = i32::try_from(manager) else {
            return fail(GlueError::invalid("manager handle"));
        };
        let state = match bridge::lookup(id) {
            Ok(state) => state,
            Err(error) => return fail(error),
        };
        let json = match text_argument(json, len, "host reply JSON", MAX_HOST_REPLY_BYTES) {
            Ok(json) => json,
            Err(error) => return fail(error),
        };
        match state.bridge.complete(request_id, status, &json) {
            Ok(()) => 0,
            Err(error) => fail(error),
        }
    })
}

/// Inject one BLE notification packet for a live connection.
///
/// # Safety
/// \`data\` must be readable for \`len\` bytes when non-empty.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_dart_host_notify(
    manager: u64,
    connection: u64,
    data: *const u8,
    len: usize,
) -> i32 {
    guard(|| unsafe {
        let Ok(id) = i32::try_from(manager) else {
            return fail(GlueError::invalid("manager handle"));
        };
        let state = match bridge::lookup(id) {
            Ok(state) => state,
            Err(error) => return fail(error),
        };
        let Some(connections) = state.host_connections.as_ref() else {
            return fail(GlueError::unsupported("host BLE connections"));
        };
        let data = match bytes_argument(data, len, 64 * 1024, "notification packet") {
            Ok(data) => data,
            Err(error) => return fail(error),
        };
        match connections.notify(connection, &data) {
            Ok(()) => 0,
            Err(error) => fail(GlueError::from(error)),
        }
    })
}

/// Inject the link-down event for a host BLE connection generation.
#[unsafe(no_mangle)]
pub extern "C" fn reyin_dart_host_disconnect(manager: u64, connection: u64) -> i32 {
    guard(|| {
        let Ok(id) = i32::try_from(manager) else {
            return fail(GlueError::invalid("manager handle"));
        };
        let state = match bridge::lookup(id) {
            Ok(state) => state,
            Err(error) => return fail(error),
        };
        let Some(connections) = state.host_connections.as_ref() else {
            return fail(GlueError::unsupported("host BLE connections"));
        };
        match connections.disconnect(connection) {
            Ok(()) => 0,
            Err(error) => fail(GlueError::from(error)),
        }
    })
}

/// Register an Android USB device descriptor for a stable address.
///
/// # Safety
/// \`address\` must be readable for \`len\` bytes until the call returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_dart_usb_register_fd(
    manager: u64,
    fd: i32,
    address: *const c_char,
    len: usize,
) -> i32 {
    guard(|| unsafe {
        let Ok(id) = i32::try_from(manager) else {
            return fail(GlueError::invalid("manager handle"));
        };
        let state = match bridge::lookup(id) {
            Ok(state) => state,
            Err(error) => return fail(error),
        };
        let address = match text_argument(address, len, "device address", 4096) {
            Ok(address) => address,
            Err(error) => return fail(error),
        };
        #[cfg(target_os = "android")]
        {
            let Some(provider) = state.providers.usb.as_ref() else {
                return fail(GlueError::unsupported("Android USB"));
            };
            match crate::host::register_usb_fd(provider, fd, &address) {
                Ok(()) => 0,
                Err(error) => fail(GlueError::from(error)),
            }
        }
        #[cfg(not(target_os = "android"))]
        {
            let _ = (fd, &state, &address);
            fail(GlueError::unsupported("Android USB file descriptors"))
        }
    })
}

/// Register an Android Bluetooth Classic (SPP) socket descriptor.
///
/// # Safety
/// \`address\` must be readable for \`len\` bytes until the call returns.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_dart_spp_register_fd(
    manager: u64,
    fd: i32,
    address: *const c_char,
    len: usize,
) -> i32 {
    guard(|| unsafe {
        let Ok(id) = i32::try_from(manager) else {
            return fail(GlueError::invalid("manager handle"));
        };
        let state = match bridge::lookup(id) {
            Ok(state) => state,
            Err(error) => return fail(error),
        };
        let address = match text_argument(address, len, "device address", 4096) {
            Ok(address) => address,
            Err(error) => return fail(error),
        };
        #[cfg(target_os = "android")]
        {
            let Some(provider) = state.providers.bt.as_ref() else {
                return fail(GlueError::unsupported("Android Bluetooth Classic"));
            };
            match crate::host::register_spp_fd(provider, fd, &address) {
                Ok(()) => 0,
                Err(error) => fail(GlueError::from(error)),
            }
        }
        #[cfg(not(target_os = "android"))]
        {
            let _ = (fd, &state, &address);
            fail(GlueError::unsupported("Android Bluetooth sockets"))
        }
    })
}

/// Answer a pending app key-store request.
///
/// \`status\` is 0 (found; \`data\`/\`len\` is the secret), 1 (not found) or 2 (error).
///
/// # Safety
/// \`data\` must be readable for \`len\` bytes when non-empty.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_dart_keystore_reply(
    manager: u64,
    request_id: u64,
    status: i32,
    data: *const u8,
    len: usize,
) -> i32 {
    guard(|| unsafe {
        let Ok(id) = i32::try_from(manager) else {
            return fail(GlueError::invalid("manager handle"));
        };
        let state = match bridge::lookup(id) {
            Ok(state) => state,
            Err(error) => return fail(error),
        };
        match status {
            0 => {
                let bytes = match bytes_argument(data, len, MAX_KEYSTORE_SECRET, "key store secret")
                {
                    Ok(bytes) => bytes,
                    Err(error) => return fail(error),
                };
                let json = serde_json::json!({"secret": wire::b64_encode(&bytes)}).to_string();
                match state.bridge.complete(request_id, 0, &json) {
                    Ok(()) => 0,
                    Err(error) => fail(error),
                }
            }
            1 => match state.bridge.complete(request_id, 0, "{\"secret\":null}") {
                Ok(()) => 0,
                Err(error) => fail(error),
            },
            _ => match state.bridge.complete(request_id, 5, "{}") {
                Ok(()) => 0,
                Err(error) => fail(error),
            },
        }
    })
}
