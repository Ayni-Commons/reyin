//! The in-memory document of a job with secret values (CORE-S1, LP-827).
//!
//! The resolved document of a `contains_secrets` job is held only in memory.
//! [`SecretDocument`] owns that buffer and overwrites it with zeros when the
//! last handle goes away: eviction from the manager's map at a terminal state,
//! a failed submit, or the manager being dropped. Handles given to an attempt
//! are reference-counted views of the same buffer ([`bytes::Bytes::from_owner`]),
//! never copies, so nothing is left behind after an attempt ends.
//!
//! Residual (R-K2, not zeroized here): the parsed label structures, the text
//! and raster pixels the renderer builds from the document, the caller's own
//! records, swap and core dumps. `forbid(unsafe_code)` rules out locking pages.

use bytes::{Bytes, BytesMut};
use zeroize::Zeroize as _;

/// A buffer that is zeroed when dropped.
pub(crate) struct SecretDocument {
    buf: BytesMut,
    /// Test probe: set at drop to whether the whole buffer was zero.
    #[cfg(test)]
    probe: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
}

impl SecretDocument {
    /// Take over `bytes`. A uniquely owned buffer (the resolved label document
    /// the engine just built) is adopted without a copy; a shared one is copied
    /// and the caller's own reference stays the caller's to clear.
    pub(crate) fn new(bytes: Bytes) -> Self {
        let buf = match bytes.try_into_mut() {
            Ok(unique) => unique,
            Err(shared) => BytesMut::from(&shared[..]),
        };
        Self {
            buf,
            #[cfg(test)]
            probe: None,
        }
    }

    /// A cheap, reference-counted handle to the buffer; the buffer is zeroed
    /// when the last handle (this one and every clone) is dropped.
    pub(crate) fn into_bytes(self) -> Bytes {
        Bytes::from_owner(self)
    }
}

impl AsRef<[u8]> for SecretDocument {
    fn as_ref(&self) -> &[u8] {
        &self.buf
    }
}

impl Drop for SecretDocument {
    fn drop(&mut self) {
        self.buf[..].zeroize();
        #[cfg(test)]
        if let Some(probe) = &self.probe {
            probe.store(
                self.buf.iter().all(|b| *b == 0),
                std::sync::atomic::Ordering::SeqCst,
            );
        }
    }
}

impl std::fmt::Debug for SecretDocument {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SecretDocument({} bytes)", self.buf.len())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn probed(data: &[u8]) -> (SecretDocument, Arc<AtomicBool>) {
        let probe = Arc::new(AtomicBool::new(false));
        let mut doc = SecretDocument::new(Bytes::from(data.to_vec()));
        doc.probe = Some(Arc::clone(&probe));
        (doc, probe)
    }

    /// `core::secret_document_zeroizing`: the buffer is zero at drop, and only at
    /// the drop of the last handle, never earlier and never left un-zeroed by a
    /// clone made for an attempt.
    #[test]
    fn secret_document_zeroizing() {
        let (doc, probe) = probed(b"CANARY-secret-document");
        assert_eq!(doc.as_ref(), b"CANARY-secret-document");
        let held = doc.into_bytes();
        let attempt = held.clone();
        let another = held.clone();
        assert_eq!(&attempt[..], b"CANARY-secret-document");
        drop(attempt);
        drop(held);
        assert!(!probe.load(Ordering::SeqCst), "a handle is still alive");
        drop(another);
        assert!(probe.load(Ordering::SeqCst), "zeroed at the last drop");
    }

    #[test]
    fn unique_bytes_are_adopted_without_a_copy() {
        let source = Bytes::from(b"adopted".to_vec());
        let address = source.as_ptr();
        let doc = SecretDocument::new(source);
        assert_eq!(doc.as_ref().as_ptr(), address);
    }

    #[test]
    fn debug_shows_no_content() {
        let (doc, _) = probed(b"hunter2");
        assert!(!format!("{doc:?}").contains("hunter2"));
    }
}
