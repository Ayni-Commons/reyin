//! Error helpers. Every failure in this crate is a [`reyin_model::Error`]
//! with a stable [`ErrorCode`]; these constructors keep the call sites short
//! and the codes consistent.

use reyin_model::{Error, ErrorCode};

/// `EInternal`: a violated internal invariant (a bug, never user input).
pub(crate) fn internal(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::EInternal, message)
}

/// `EJournal`: the on-disk journal failed.
pub(crate) fn journal(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::EJournal, message)
}

/// `EJournal` that a retry may cure (a transient I/O failure, not a proven defect).
pub(crate) fn retryable_journal(message: impl Into<String>) -> Error {
    Error::retryable(ErrorCode::EJournal, message)
}

/// `EInvalidDocument`: the document or its geometry cannot be printed.
pub(crate) fn invalid(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::EInvalidDocument, message)
}

/// `EDocumentTooLarge`: a document-controlled size exceeds a hard limit.
pub(crate) fn too_large(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::EDocumentTooLarge, message)
}

/// `EUnsupportedFormat`: this build or printer cannot take the document.
pub(crate) fn unsupported_format(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::EUnsupportedFormat, message)
}

/// Map a `rusqlite` error into `EJournal`, keeping the cause.
pub(crate) fn from_sqlite(e: rusqlite::Error) -> Error {
    journal(format!("sqlite: {e}")).with_source(e)
}

/// Map an I/O error from spool handling into `EJournal`, keeping the cause.
pub(crate) fn from_io(context: &str, e: std::io::Error) -> Error {
    journal(format!("{context}: {e}")).with_source(e)
}

/// Lock a mutex, ignoring poisoning (the guarded data is safe to observe
/// after a panic; same pattern as `MockBackend` in the transports).
pub(crate) fn lock<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[allow(dead_code)]
fn _lock_used() {}
