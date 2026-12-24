//! The request table: process-wide request numbers, one pending slot per request, and the one C
//! entry the native side answers through.

use std::collections::HashMap;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::task::{Poll, Waker};
use std::time::Duration;

use reyin_target::NativeError;

/// The version of the vtable. The host reports the version it speaks (`reyin_host_version` on
/// iOS); `BridgeHost::new` compares it with this one and refuses a host that answers another.
pub const BRIDGE_VERSION: u32 = 1;

/// The longest reply, in bytes, Rust takes from the native side.
pub const MAX_REPLY_BYTES: usize = 64 * 1024;

/// The deadline of the operations that have one (the folders and the system browser).
pub const DEADLINE: Duration = Duration::from_secs(30);

/// The calls into the native host, as a table of one function. `host` is the value the native
/// side registered with it (a test's script, or null); it is handed back on each call.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct HostVtable {
    /// [`BRIDGE_VERSION`].
    pub version: u32,
    /// An opaque value passed back to `request`.
    pub host: *mut c_void,
    /// Starts request `id` described by the `len` bytes of JSON at `json` (valid only during
    /// the call). The native side answers with [`reyin_host_complete`], exactly once.
    pub request: unsafe extern "C" fn(host: *mut c_void, id: u64, json: *const u8, len: usize),
}

// SAFETY: the table holds a function pointer and an opaque value that Rust never dereferences;
// the native side that registered the value is responsible for using it from any thread.
#[allow(unsafe_code)]
unsafe impl Send for HostVtable {}
// SAFETY: as above; the table is read-only.
#[allow(unsafe_code)]
unsafe impl Sync for HostVtable {}

/// What a request asks for (it decides how a late answer is treated).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestKind {
    /// The app's folders.
    Paths,
    /// The file picker: a late answer holds a copy that must be deleted.
    PickFile,
    /// The confirmation window.
    Confirm,
    /// The save window: the native side deletes the document it made when the request is
    /// dropped, and Rust's own copy belongs to the editor, so a late answer holds nothing for
    /// the bridge to clean up.
    SaveFile,
    /// The system browser.
    OpenUrl,
    /// A Bluetooth LE operation (`ble`): bounded by the caller; a late answer holds nothing to
    /// clean up.
    Ble,
}

pub(crate) enum Slot {
    Waiting {
        kind: RequestKind,
        waker: Option<Waker>,
    },
    Done(Result<serde_json::Value, NativeError>),
    /// The asker is gone (dropped or cancelled): an answer is cleaned up, never delivered.
    Abandoned(RequestKind),
}

fn table() -> &'static Mutex<HashMap<u64, Slot>> {
    static TABLE: OnceLock<Mutex<HashMap<u64, Slot>>> = OnceLock::new();
    TABLE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lock() -> std::sync::MutexGuard<'static, HashMap<u64, Slot>> {
    table().lock().unwrap_or_else(|e| e.into_inner())
}

/// The folder picked copies live in; set when the folders are known. A late picker answer is
/// deleted when it lies inside it.
static PICKS: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();

pub(crate) fn set_picks(path: PathBuf) {
    let cell = PICKS.get_or_init(|| Mutex::new(None));
    *cell.lock().unwrap_or_else(|e| e.into_inner()) = Some(path);
}

fn picks() -> Option<PathBuf> {
    PICKS
        .get()?
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// A new request number: process-wide, never reused.
pub(crate) fn next_id() -> u64 {
    NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

pub(crate) fn register(id: u64, kind: RequestKind) {
    lock().insert(id, Slot::Waiting { kind, waker: None });
}

/// Polls request `id`: the answer once it came, otherwise remembers the waker.
pub(crate) fn poll(id: u64, waker: &Waker) -> Poll<Result<serde_json::Value, NativeError>> {
    let mut guard = lock();
    match guard.remove(&id) {
        Some(Slot::Done(answer)) => Poll::Ready(answer),
        Some(Slot::Waiting { kind, .. }) => {
            guard.insert(
                id,
                Slot::Waiting {
                    kind,
                    waker: Some(waker.clone()),
                },
            );
            Poll::Pending
        }
        // Cancelled by Rust: the asker sees the cancel at once, and the slot stays so the native
        // side's late answer is still cleaned up.
        Some(Slot::Abandoned(kind)) => {
            guard.insert(id, Slot::Abandoned(kind));
            Poll::Ready(Err(NativeError::Cancelled))
        }
        None => Poll::Ready(Err(NativeError::Cancelled)),
    }
}

/// Ends interest in `id`: a later answer is cleaned up, and a waiting asker is woken so it sees
/// the cancel. Returns whether the request was still waiting.
pub(crate) fn abandon(id: u64) -> bool {
    let mut guard = lock();
    match guard.remove(&id) {
        Some(Slot::Waiting { kind, waker }) => {
            guard.insert(id, Slot::Abandoned(kind));
            drop(guard);
            if let Some(w) = waker {
                w.wake();
            }
            true
        }
        // Delivered but never taken: the copy of a picker answer is cleaned up here.
        Some(Slot::Done(Ok(value))) => {
            drop(guard);
            delete_pick(&value);
            false
        }
        Some(Slot::Done(Err(_))) | Some(Slot::Abandoned(_)) | None => false,
    }
}

/// Fails `id` with `error` (a host deadline). Only a request still waiting changes.
pub(crate) fn expire(id: u64, error: NativeError) {
    let waker = {
        let mut guard = lock();
        match guard.remove(&id) {
            Some(Slot::Waiting { waker, .. }) => {
                // Recorded as failed. A later answer finds a finished slot and is dropped (a
                // picked copy it names is deleted), so nothing is delivered twice.
                guard.insert(id, Slot::Done(Err(error)));
                waker
            }
            Some(other) => {
                guard.insert(id, other);
                None
            }
            None => None,
        }
    };
    if let Some(w) = waker {
        w.wake();
    }
}

/// Deletes the copy a picker answer names, when it is a regular file inside the picks folder.
fn delete_pick(value: &serde_json::Value) {
    let Some(path) = value.get("path").and_then(serde_json::Value::as_str) else {
        return;
    };
    delete_inside_picks(std::path::Path::new(path));
}

fn delete_inside_picks(path: &std::path::Path) {
    if is_pick(path) {
        let _ = std::fs::remove_file(path);
    }
}

/// Whether `path` is a regular file, not a link, directly inside the picks folder.
pub(crate) fn is_pick(path: &std::path::Path) -> bool {
    let Some(folder) = picks().and_then(|p| p.canonicalize().ok()) else {
        return false;
    };
    // The folder is canonical; the file's folder must be too, and the file must not be a link.
    path.symlink_metadata().is_ok_and(|meta| meta.is_file())
        && path
            .parent()
            .and_then(|p| p.canonicalize().ok())
            .is_some_and(|parent| parent == folder)
}

/// What Back calls: set once by the editor, read from the native main thread.
static BACK: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

/// Registers the one listener of the Back button. It returns `false`, and keeps the first
/// listener, when one is already set. The listener runs on the native main thread, so it must
/// only hand a message to another thread and return.
pub fn on_back(listener: Box<dyn Fn() + Send + Sync>) -> bool {
    BACK.set(listener).is_ok()
}

/// The native Back button: calls the listener and answers `true`, or answers `false` when there
/// is none (the native side then leaves by itself). It carries no data, so it can only ask the
/// editor to close something; it can never confirm, print or save.
pub fn back() -> bool {
    BACK.get().map(|listener| listener()).is_some()
}

fn category(status: i32) -> NativeError {
    match status {
        1 => NativeError::Timeout,
        2 => NativeError::Gone,
        3 => NativeError::Busy,
        4 => NativeError::Permission,
        5 => NativeError::Cancelled,
        _ => NativeError::Internal,
    }
}

/// Takes in the native answer to request `id`: status 0 is success with `text` as JSON; any
/// other status is a fixed category and the text is ignored.
pub(crate) fn complete(id: u64, status: i32, text: &[u8]) {
    let answer: Result<serde_json::Value, NativeError> = if status != 0 {
        Err(category(status))
    } else if text.len() > MAX_REPLY_BYTES {
        Err(NativeError::Internal)
    } else {
        serde_json::from_slice(text).map_err(|_| NativeError::Internal)
    };
    let waker = {
        let mut guard = lock();
        match guard.remove(&id) {
            Some(Slot::Waiting { waker, .. }) => {
                guard.insert(id, Slot::Done(answer));
                waker
            }
            Some(Slot::Abandoned(kind)) => {
                drop(guard);
                if kind == RequestKind::PickFile
                    && let Ok(value) = &answer
                {
                    delete_pick(value);
                }
                None
            }
            // Answered twice, or after a deadline: the first outcome stands. A picked copy named
            // by the later answer is deleted, unless it is the very file the first answer holds.
            Some(done @ Slot::Done(_)) => {
                let same_file = matches!(&done, Slot::Done(Ok(first))
                    if matches!((&answer, first), (Ok(a), b) if a.get("path") == b.get("path")));
                guard.insert(id, done);
                drop(guard);
                if !same_file && let Ok(value) = &answer {
                    delete_pick(value);
                }
                None
            }
            None => None,
        }
    };
    if let Some(w) = waker {
        w.wake();
    }
}

/// The number of bytes of an array the Kotlin host hands over that may be copied: its length when
/// it is not negative and at most `limit`, otherwise nothing. It is checked before a byte is
/// copied, so an oversized answer is never read.
#[cfg(any(test, target_os = "android"))]
pub(crate) fn copy_length(length: i32, limit: usize) -> Option<usize> {
    usize::try_from(length).ok().filter(|&n| n <= limit)
}

/// The C entry the native host answers through, exactly once per request.
///
/// `json` points at `len` bytes valid for the call.
///
/// # Safety
///
/// `json` must be null with `len` zero, or point at `len` readable bytes for the duration of
/// the call.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reyin_host_complete(id: u64, status: i32, json: *const u8, len: usize) {
    let text: &[u8] = if json.is_null() || len == 0 {
        &[]
    } else if len > MAX_REPLY_BYTES {
        // Never read an oversize buffer.
        complete(id, 6, &[]);
        return;
    } else {
        // SAFETY: the caller promises `len` readable bytes at `json` for this call, and `len`
        // was just bounded.
        unsafe { std::slice::from_raw_parts(json, len) }
    };
    complete(id, status, text);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn an_array_from_kotlin_is_copied_only_when_its_length_is_within_the_limit() {
        assert_eq!(copy_length(-1, MAX_REPLY_BYTES), None, "negative");
        assert_eq!(
            copy_length(i32::MIN, MAX_REPLY_BYTES),
            None,
            "most negative"
        );
        assert_eq!(copy_length(0, MAX_REPLY_BYTES), Some(0), "empty");
        assert_eq!(
            copy_length(MAX_REPLY_BYTES as i32, MAX_REPLY_BYTES),
            Some(MAX_REPLY_BYTES),
            "at the limit"
        );
        assert_eq!(
            copy_length(MAX_REPLY_BYTES as i32 + 1, MAX_REPLY_BYTES),
            None,
            "one over"
        );
        assert_eq!(copy_length(i32::MAX, MAX_REPLY_BYTES), None, "far over");
    }

    /// The listener is process-wide and set once, so the whole story is one test, in order.
    #[test]
    fn back_has_one_listener_set_once_and_answers_false_without_it() {
        assert!(!back(), "no listener yet: the host leaves by itself");

        let first = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&first);
        assert!(on_back(Box::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        })));
        assert!(back());
        assert_eq!(first.load(Ordering::SeqCst), 1);

        let second = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&second);
        assert!(
            !on_back(Box::new(move || {
                counter.fetch_add(1, Ordering::SeqCst);
            })),
            "a second listener is refused"
        );
        assert!(back());
        assert_eq!(first.load(Ordering::SeqCst), 2, "the first one stays");
        assert_eq!(second.load(Ordering::SeqCst), 0);
    }
}
