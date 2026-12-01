//! The cursor of a poll and the store that keeps it (HK-P2, RR-17).
//!
//! A cursor is a small opaque text the poll source makes (for the preset source, the UTC time of
//! the newest item it has seen). It comes from platform data, so it is untrusted: at most 256
//! bytes, a narrow character set, and it only ever travels as an encoded query value, never as
//! part of a host or a path.
//!
//! [`CursorStore`] is the trait the host implements over `automation.db` (the SQLite store of the
//! facade). [`MemoryCursorStore`] is the in-memory reference; both must pass
//! [`crate::testkit::run_cursor_contract`].

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use reyin_flow::BoxFuture;

use crate::inbound::StoreError;
use crate::types::{ConnectionId, TriggerName};

/// The longest cursor, in bytes.
pub const MAX_CURSOR_BYTES: usize = 256;

/// The most cursors the in-memory store keeps; a full store refuses a new one.
pub const MAX_MEMORY_CURSORS: usize = 4096;

/// Why a cursor text was refused. A fixed sentence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("invalid cursor")]
pub struct CursorError;

/// An opaque cursor: 1 to 256 bytes of `[A-Za-z0-9._:+-]`.
/// Cursors made by this crate are fixed-width UTC times, so the derived order is time order.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Cursor(String);

impl Cursor {
    /// Parses a cursor.
    ///
    /// # Errors
    ///
    /// [`CursorError`] when the text is empty, too long or has a byte outside the set.
    pub fn parse(s: &str) -> Result<Self, CursorError> {
        let ok = !s.is_empty()
            && s.len() <= MAX_CURSOR_BYTES
            && s.bytes().all(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'+' | b'-')
            });
        if ok {
            Ok(Self(s.to_owned()))
        } else {
            Err(CursorError)
        }
    }

    /// A cursor made of a time this crate formatted itself (`YYYY-MM-DDTHH:MM:SSZ`, always in the
    /// character set and under the length limit).
    pub(crate) const fn from_formatted(s: String) -> Self {
        Self(s)
    }

    /// The cursor text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Cursor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // A cursor is a position in a customer's order history: log its size, not its text.
        write!(f, "Cursor({} bytes)", self.0.len())
    }
}

/// The store of cursors, one per `(connection, trigger)`.
///
/// `commit` is atomic: after it returns, `load` gives the new value, also after a restart; on an
/// error the old value stays. A commit of the value already stored is a no-op.
pub trait CursorStore: Send + Sync {
    /// The committed cursor, or `None` when there is none.
    ///
    /// # Errors
    ///
    /// [`StoreError`].
    fn load<'a>(
        &'a self,
        connection: &'a ConnectionId,
        trigger: &'a TriggerName,
    ) -> BoxFuture<'a, Result<Option<Cursor>, StoreError>>;

    /// Replaces the cursor.
    ///
    /// # Errors
    ///
    /// [`StoreError::Full`] when the store cannot hold another cursor, other [`StoreError`]s
    /// when it cannot answer now.
    fn commit<'a>(
        &'a self,
        connection: &'a ConnectionId,
        trigger: &'a TriggerName,
        cursor: Cursor,
    ) -> BoxFuture<'a, Result<(), StoreError>>;
}

#[derive(Default)]
struct MemState {
    map: HashMap<(ConnectionId, TriggerName), Cursor>,
    fail_commits: u32,
}

/// The storage behind [`MemoryCursorStore`]; clones share it, so a restart is a new store over
/// the same storage.
#[derive(Clone, Default)]
pub struct MemoryCursorStorage {
    inner: Arc<Mutex<MemState>>,
}

impl fmt::Debug for MemoryCursorStorage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MemoryCursorStorage")
    }
}

impl MemoryCursorStorage {
    /// Empty storage.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A store over this storage.
    #[must_use]
    pub fn open(&self) -> MemoryCursorStore {
        MemoryCursorStore {
            storage: self.clone(),
        }
    }

    /// Test seam: the next `n` commits fail with [`StoreError::Unavailable`] and record nothing.
    pub fn fail_next_commits(&self, n: u32) {
        self.lock().fail_commits = n;
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MemState> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The in-memory reference store. It does not survive the process.
#[derive(Clone, Debug)]
pub struct MemoryCursorStore {
    storage: MemoryCursorStorage,
}

impl MemoryCursorStore {
    /// A store over fresh storage.
    #[must_use]
    pub fn new() -> Self {
        MemoryCursorStorage::new().open()
    }

    /// Test seam: see [`MemoryCursorStorage::fail_next_commits`].
    pub fn fail_next_commits(&self, n: u32) {
        self.storage.fail_next_commits(n);
    }
}

impl Default for MemoryCursorStore {
    fn default() -> Self {
        Self::new()
    }
}

impl CursorStore for MemoryCursorStore {
    fn load<'a>(
        &'a self,
        connection: &'a ConnectionId,
        trigger: &'a TriggerName,
    ) -> BoxFuture<'a, Result<Option<Cursor>, StoreError>> {
        Box::pin(async move {
            Ok(self
                .storage
                .lock()
                .map
                .get(&(connection.clone(), trigger.clone()))
                .cloned())
        })
    }

    fn commit<'a>(
        &'a self,
        connection: &'a ConnectionId,
        trigger: &'a TriggerName,
        cursor: Cursor,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        Box::pin(async move {
            let mut s = self.storage.lock();
            if s.fail_commits > 0 {
                s.fail_commits -= 1;
                return Err(StoreError::Unavailable);
            }
            let key = (connection.clone(), trigger.clone());
            if !s.map.contains_key(&key) && s.map.len() >= MAX_MEMORY_CURSORS {
                return Err(StoreError::Full);
            }
            s.map.insert(key, cursor);
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_grammar_table() {
        for ok in ["2026-11-19T10:00:00Z", "a", &"x".repeat(256)] {
            assert!(Cursor::parse(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "a b",
            "a/b",
            "a?b",
            "a&b",
            "é",
            "a\nb",
            "a%20",
            &"x".repeat(257),
        ] {
            assert!(Cursor::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn debug_shows_no_text() {
        let c = Cursor::parse("2026-11-19T10:00:00Z").unwrap();
        assert!(!format!("{c:?}").contains("2026"));
    }

    #[tokio::test]
    async fn memory_store_passes_the_contract() {
        let report = crate::testkit::run_memory_cursor_contract().await;
        report.assert_nothing_skipped();
        assert!(report.run.contains(&"cursor::survives_restart"));
    }

    #[tokio::test]
    async fn memory_store_is_bounded() {
        let s = MemoryCursorStore::new();
        let c = ConnectionId::parse("c").unwrap();
        for i in 0..MAX_MEMORY_CURSORS {
            let t = TriggerName::parse(&format!("t{i}")).unwrap();
            s.commit(&c, &t, Cursor::parse("a").unwrap()).await.unwrap();
        }
        let extra = TriggerName::parse("extra").unwrap();
        assert_eq!(
            s.commit(&c, &extra, Cursor::parse("a").unwrap()).await,
            Err(StoreError::Full)
        );
        // An existing key can still be replaced.
        let t0 = TriggerName::parse("t0").unwrap();
        s.commit(&c, &t0, Cursor::parse("b").unwrap())
            .await
            .unwrap();
    }
}
