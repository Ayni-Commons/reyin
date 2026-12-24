//! Local SQLite store shared by the sync client and the self-hosted hub.
//!
//! The client keeps item changes, snapshots, blobs and the verified roster; the
//! hub keeps the same tables plus membership, leases and counters. All values
//! are opaque to SQLite: secrets and item bytes are already encrypted when they
//! arrive here.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};

use crate::codec::DeviceRecord;
use crate::error::SyncError;
use crate::ids::{DeviceId, ItemId};

/// A snapshot header: item, covered cursor, epoch, uploading device, ciphertext size.
pub type SnapshotHeader = (ItemId, u64, u32, DeviceId, usize);

/// One stored change with the workspace cursor assigned by whichever side stored it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredChange {
    /// Monotonically increasing workspace cursor.
    pub cursor: u64,
    /// The item.
    pub item: ItemId,
    /// Per-item client sequence number.
    pub seq: u64,
    /// Key epoch.
    pub epoch: u32,
    /// Sending device.
    pub device: DeviceId,
    /// Sealed change bytes.
    pub ciphertext: Vec<u8>,
    /// Change signature.
    pub signature: [u8; 64],
}

/// One encrypted snapshot covering changes up to a cursor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    /// The item.
    pub item: ItemId,
    /// The device that uploaded the snapshot.
    pub device: DeviceId,
    /// Cursor covered by this snapshot.
    pub upto_cursor: u64,
    /// Key epoch.
    pub epoch: u32,
    /// Sealed snapshot bytes.
    pub ciphertext: Vec<u8>,
    /// Snapshot signature.
    pub signature: [u8; 64],
}

/// One directory entry (printer presence).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredDirectoryEntry {
    /// HMAC of the printer id.
    pub printer_key: [u8; 32],
    /// Encrypted details.
    pub ciphertext: Vec<u8>,
    /// Unix seconds when the lease expires.
    pub lease_expires_at: i64,
}

/// A verified roster record plus its signature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredRecord {
    /// The record.
    pub record: DeviceRecord,
    /// Admin signature over the canonical record bytes.
    pub signature: [u8; 64],
}

/// A locally reserved counter block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredCounterBlock {
    /// HMAC counter key.
    pub key: [u8; 32],
    /// First value.
    pub start: u64,
    /// Block size.
    pub size: u32,
}

/// The SQLite store: one connection, serialized by the caller.
pub struct Store {
    connection: Connection,
    /// The `<database>.lock` file a hub store holds locked for its whole life
    /// (see [`Store::open_hub`]); `None` for client and in-memory stores.
    _hub_lock: Option<std::fs::File>,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Store(..)")
    }
}

impl Store {
    /// Unix seconds from the system clock.
    pub fn now_secs() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_secs() as i64)
            .unwrap_or(0)
    }

    /// Open (or create) a file-backed store and run migrations.
    ///
    /// This takes no lock: it is the open for client databases. A hub store is
    /// opened with [`Store::open_hub`].
    pub fn open(path: &Path) -> Result<Self, SyncError> {
        let connection = Connection::open(path).map_err(store_error)?;
        Self::from_connection(connection, None)
    }

    /// Open (or create) a hub store: like [`Store::open`], and also take an
    /// exclusive advisory lock on `<database>.lock` next to it, held for the
    /// life of the returned `Store`.
    ///
    /// A hub keeps state in memory (the used-ticket ledger, pairing offers,
    /// leases) that is only correct while one process owns the store, so a
    /// second hub process on the same database must not start. The lock file is
    /// created with mode 0600 and never truncated; the operating system drops
    /// the lock when the process exits, and a leftover file is reused.
    ///
    /// # Errors
    /// [`SyncError::Store`] when another process holds the lock, when the lock
    /// cannot be taken at all (a platform or file system without advisory
    /// locks; the hub then fails closed), or when the database cannot be opened.
    pub fn open_hub(path: &Path) -> Result<Self, SyncError> {
        let lock = acquire_hub_lock(path)?;
        let connection = Connection::open(path).map_err(store_error)?;
        Self::from_connection(connection, Some(lock))
    }

    /// Open an in-memory store for tests and short-lived daemons.
    pub fn open_in_memory() -> Result<Self, SyncError> {
        let connection = Connection::open_in_memory().map_err(store_error)?;
        Self::from_connection(connection, None)
    }

    fn from_connection(
        connection: Connection,
        hub_lock: Option<std::fs::File>,
    ) -> Result<Self, SyncError> {
        connection
            .pragma_update(None, "journal_mode", "WAL")
            .map_err(store_error)?;
        connection
            .pragma_update(None, "foreign_keys", "ON")
            .map_err(store_error)?;
        let store = Self {
            connection,
            _hub_lock: hub_lock,
        };
        store.migrate()?;
        store.migrate_legacy()?;
        Ok(store)
    }

    fn migrate(&self) -> Result<(), SyncError> {
        self.connection
            .execute_batch(
                "
                CREATE TABLE IF NOT EXISTS meta (
                    key TEXT PRIMARY KEY,
                    value BLOB NOT NULL
                );
                CREATE TABLE IF NOT EXISTS changes (
                    cursor INTEGER PRIMARY KEY AUTOINCREMENT,
                    item TEXT NOT NULL,
                    seq INTEGER NOT NULL,
                    epoch INTEGER NOT NULL,
                    device TEXT NOT NULL,
                    ct BLOB NOT NULL,
                    sig BLOB NOT NULL,
                    UNIQUE (item, seq, device)
                );
                CREATE TABLE IF NOT EXISTS items (
                    id TEXT PRIMARY KEY,
                    kind TEXT NOT NULL,
                    doc BLOB NOT NULL
                );
                CREATE TABLE IF NOT EXISTS snapshots (
                    item TEXT PRIMARY KEY,
                    upto_cursor INTEGER NOT NULL,
                    epoch INTEGER NOT NULL,
                    ct BLOB NOT NULL,
                    sig BLOB NOT NULL,
                    device TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS blobs (
                    id BLOB NOT NULL,
                    part INTEGER NOT NULL,
                    parts INTEGER NOT NULL DEFAULT 0,
                    ct BLOB NOT NULL,
                    PRIMARY KEY (id, part)
                );
                CREATE TABLE IF NOT EXISTS directory (
                    printer_key BLOB PRIMARY KEY,
                    ct BLOB NOT NULL,
                    lease_expires_at INTEGER NOT NULL
                );
                CREATE TABLE IF NOT EXISTS roster (
                    device TEXT PRIMARY KEY,
                    record BLOB NOT NULL,
                    sig BLOB NOT NULL
                );
                CREATE TABLE IF NOT EXISTS seq_watermarks (
                    item TEXT NOT NULL,
                    device TEXT NOT NULL,
                    seq INTEGER NOT NULL,
                    PRIMARY KEY (item, device)
                );
                CREATE TABLE IF NOT EXISTS snapshot_acks (
                    item TEXT NOT NULL,
                    device TEXT NOT NULL,
                    upto_cursor INTEGER NOT NULL,
                    PRIMARY KEY (item, device)
                );
                CREATE TABLE IF NOT EXISTS counters (
                    key BLOB NOT NULL,
                    start INTEGER NOT NULL,
                    size INTEGER NOT NULL,
                    PRIMARY KEY (key, start)
                );
                ",
            )
            .map_err(store_error)
    }

    /// Store a new key epoch and its rotation wraps in one transaction.
    pub fn store_rotation(&self, epoch: u32, wraps: &[u8], sig: &[u8]) -> Result<(), SyncError> {
        let transaction = self
            .connection
            .unchecked_transaction()
            .map_err(store_error)?;
        transaction
            .execute(
                "INSERT INTO meta (key, value) VALUES ('key_epoch', ?1)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                params![&epoch.to_be_bytes()],
            )
            .map_err(store_error)?;
        transaction
            .execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                params![format!("rotation:{epoch}"), wraps],
            )
            .map_err(store_error)?;
        transaction
            .execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                params![format!("rotation-sig:{epoch}"), sig],
            )
            .map_err(store_error)?;
        transaction.commit().map_err(store_error)
    }

    fn migrate_legacy(&self) -> Result<(), SyncError> {
        let mut statement = self
            .connection
            .prepare("PRAGMA table_info(snapshots)")
            .map_err(store_error)?;
        let columns = statement
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(store_error)?;
        let mut has_device = false;
        for column in columns {
            if column.map_err(store_error)? == "device" {
                has_device = true;
            }
        }
        if !has_device {
            self.connection
                .execute_batch(
                    "ALTER TABLE snapshots ADD COLUMN device TEXT NOT NULL DEFAULT '';
                     DELETE FROM snapshots WHERE device = '';",
                )
                .map_err(store_error)?;
        }
        let mut statement = self
            .connection
            .prepare("PRAGMA table_info(blobs)")
            .map_err(store_error)?;
        let columns = statement
            .query_map([], |row| row.get::<_, String>(1))
            .map_err(store_error)?;
        let mut has_parts = false;
        for column in columns {
            if column.map_err(store_error)? == "parts" {
                has_parts = true;
            }
        }
        if !has_parts {
            self.connection
                .execute_batch("ALTER TABLE blobs ADD COLUMN parts INTEGER NOT NULL DEFAULT 0;")
                .map_err(store_error)?;
        }
        // Legacy rows get the count of chunks stored for their id; this also
        // heals rows written by an earlier schema that carried the column but
        // no total (a blob without chunks cannot be assembled anyway).
        self.connection
            .execute_batch(
                "UPDATE blobs SET parts = (SELECT COUNT(*) FROM blobs b WHERE b.id = blobs.id)
                     WHERE parts = 0;",
            )
            .map_err(store_error)?;
        Ok(())
    }

    /// Remove a meta value.
    pub fn remove_meta(&self, key: &str) -> Result<(), SyncError> {
        self.connection
            .execute("DELETE FROM meta WHERE key = ?1", [key])
            .map_err(store_error)?;
        Ok(())
    }

    /// Read a meta value.
    /// Read a store metadata value.
    pub fn meta(&self, key: &str) -> Result<Option<Vec<u8>>, SyncError> {
        self.connection
            .query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| {
                row.get::<_, Vec<u8>>(0)
            })
            .optional()
            .map_err(store_error)
    }

    /// Write a meta value.
    /// Write a store metadata value.
    pub fn set_meta(&self, key: &str, value: &[u8]) -> Result<(), SyncError> {
        self.connection
            .execute(
                "INSERT INTO meta (key, value) VALUES (?1, ?2)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )
            .map_err(store_error)?;
        Ok(())
    }

    /// Write several meta values in one transaction: all of them or none.
    ///
    /// # Errors
    /// [`SyncError::Store`] when the transaction cannot start, a write fails or
    /// the commit fails; nothing is written then.
    pub fn set_metas(&self, entries: &[(&str, &[u8])]) -> Result<(), SyncError> {
        let transaction = self
            .connection
            .unchecked_transaction()
            .map_err(store_error)?;
        for (key, value) in entries {
            transaction
                .execute(
                    "INSERT INTO meta (key, value) VALUES (?1, ?2)
                     ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                    params![key, value],
                )
                .map_err(store_error)?;
        }
        transaction.commit().map_err(store_error)
    }

    /// Make every write of one meta key fail (tests of the all-or-nothing
    /// ledger write).
    #[cfg(test)]
    pub(crate) fn fail_meta_writes_for_test(&self, key: &str) {
        assert!(!key.contains('\''), "test keys are plain");
        let sql = format!(
            "CREATE TRIGGER fail_meta_insert BEFORE INSERT ON meta WHEN NEW.key = '{key}'
             BEGIN SELECT RAISE(ABORT, 'injected write failure'); END;
             CREATE TRIGGER fail_meta_update BEFORE UPDATE ON meta WHEN NEW.key = '{key}'
             BEGIN SELECT RAISE(ABORT, 'injected write failure'); END;"
        );
        self.connection
            .execute_batch(&sql)
            .expect("install the failure trigger");
    }

    /// Append a change and return its cursor.
    /// Append a sealed change and return its workspace cursor (idempotent).
    pub fn append_change(
        &self,
        item: ItemId,
        seq: u64,
        epoch: u32,
        device: DeviceId,
        ciphertext: &[u8],
        signature: &[u8; 64],
    ) -> Result<u64, SyncError> {
        let signature = signature.to_vec();
        self.connection
            .execute(
                "INSERT OR IGNORE INTO changes (item, seq, epoch, device, ct, sig)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    item.as_str(),
                    to_i64(seq)?,
                    i64::from(epoch),
                    device.as_str(),
                    ciphertext,
                    signature
                ],
            )
            .map_err(store_error)?;
        self.connection
            .execute(
                "INSERT INTO seq_watermarks (item, device, seq) VALUES (?1, ?2, ?3)
                 ON CONFLICT (item, device) DO UPDATE SET seq = MAX(seq, excluded.seq)",
                params![item.as_str(), device.as_str(), to_i64(seq)?],
            )
            .map_err(store_error)?;
        let cursor = self
            .connection
            .query_row(
                "SELECT cursor FROM changes WHERE item = ?1 AND seq = ?2 AND device = ?3",
                params![item.as_str(), to_i64(seq)?, device.as_str()],
                |row| row.get::<_, i64>(0),
            )
            .map_err(store_error)?;
        from_i64(cursor)
    }

    /// The newest stored cursor, or 0 when empty.
    pub fn latest_cursor(&self) -> Result<u64, SyncError> {
        let cursor = self
            .connection
            .query_row("SELECT COALESCE(MAX(cursor), 0) FROM changes", [], |row| {
                row.get::<_, i64>(0)
            })
            .map_err(store_error)?;
        from_i64(cursor)
    }

    /// Changes after a cursor, oldest first, bounded by a limit.
    pub fn changes_since(&self, since: u64, limit: usize) -> Result<Vec<StoredChange>, SyncError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT cursor, item, seq, epoch, device, ct, sig
                 FROM changes WHERE cursor > ?1 ORDER BY cursor LIMIT ?2",
            )
            .map_err(store_error)?;
        let rows = statement
            .query_map(params![to_i64(since)?, to_i64(limit as u64)?], |row| {
                let item: String = row.get(1)?;
                let device: String = row.get(4)?;
                let sig: Vec<u8> = row.get(6)?;
                Ok((
                    row.get::<_, i64>(0)?,
                    item,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    device,
                    row.get::<_, Vec<u8>>(5)?,
                    sig,
                ))
            })
            .map_err(store_error)?;
        let mut changes = Vec::new();
        for row in rows {
            let (cursor, item, seq, epoch, device, ciphertext, signature) =
                row.map_err(store_error)?;
            changes.push(StoredChange {
                cursor: from_i64(cursor)?,
                item: item.parse()?,
                seq: u64::try_from(seq).map_err(|_| SyncError::Store("negative seq".into()))?,
                epoch: u32::try_from(epoch)
                    .map_err(|_| SyncError::Store("negative epoch".into()))?,
                device: device.parse()?,
                ciphertext,
                signature: fixed_64(&signature)?,
            });
        }
        Ok(changes)
    }

    /// Store (or replace) a serialized item document.
    pub fn put_item(&self, item: ItemId, kind: &str, document: &[u8]) -> Result<(), SyncError> {
        self.connection
            .execute(
                "INSERT INTO items (id, kind, doc) VALUES (?1, ?2, ?3)
                 ON CONFLICT (id) DO UPDATE SET kind = excluded.kind, doc = excluded.doc",
                params![item.as_str(), kind, document],
            )
            .map_err(store_error)?;
        Ok(())
    }

    /// Read a serialized item document and its kind.
    pub fn item(&self, item: ItemId) -> Result<Option<(String, Vec<u8>)>, SyncError> {
        self.connection
            .query_row(
                "SELECT kind, doc FROM items WHERE id = ?1",
                [item.as_str()],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?)),
            )
            .optional()
            .map_err(store_error)
    }

    /// All stored item ids and kinds, ordered by id.
    pub fn items(&self) -> Result<Vec<(ItemId, String)>, SyncError> {
        let mut statement = self
            .connection
            .prepare("SELECT id, kind FROM items ORDER BY id")
            .map_err(store_error)?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(store_error)?;
        let mut items = Vec::new();
        for row in rows {
            let (id, kind) = row.map_err(store_error)?;
            items.push((id.parse()?, kind));
        }
        Ok(items)
    }

    /// Whether any change or snapshot exists for an item (workspace-wide).
    pub fn item_exists(&self, item: ItemId) -> Result<bool, SyncError> {
        let row = self
            .connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM changes WHERE item = ?1)
                    OR EXISTS(SELECT 1 FROM snapshots WHERE item = ?1)",
                [item.as_str()],
                |row| row.get::<_, i64>(0),
            )
            .map_err(store_error)?;
        Ok(row != 0)
    }

    /// Snapshot headers without loading ciphertext.
    pub fn snapshot_headers(&self) -> Result<Vec<SnapshotHeader>, SyncError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT item, upto_cursor, epoch, device, LENGTH(ct) FROM snapshots ORDER BY item",
            )
            .map_err(store_error)?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })
            .map_err(store_error)?;
        let mut headers = Vec::new();
        for row in rows {
            let (item, cursor, epoch, device, len) = row.map_err(store_error)?;
            headers.push((
                item.parse()?,
                from_i64(cursor)?,
                u32::try_from(epoch).map_err(|_| SyncError::Store("negative epoch".to_string()))?,
                device.parse()?,
                len.max(0) as usize,
            ));
        }
        Ok(headers)
    }

    /// One snapshot acknowledgement cursor for a device/item.
    pub fn ack_cursor(&self, item: ItemId, device: DeviceId) -> Result<Option<u64>, SyncError> {
        let value = self
            .connection
            .query_row(
                "SELECT upto_cursor FROM snapshot_acks WHERE item = ?1 AND device = ?2",
                params![item.as_str(), device.as_str()],
                |row| row.get::<_, i64>(0),
            )
            .optional()
            .map_err(store_error)?;
        value.map(from_i64).transpose()
    }

    /// Number of live directory rows.
    pub fn directory_live_count(&self, now: i64) -> Result<usize, SyncError> {
        let row = self
            .connection
            .query_row(
                "SELECT COUNT(*) FROM directory WHERE lease_expires_at > ?1",
                [now],
                |row| row.get::<_, i64>(0),
            )
            .map_err(store_error)?;
        Ok(row.max(0) as usize)
    }

    /// Whether one directory row exists (live or expired).
    pub fn directory_contains(&self, key: &[u8; 32]) -> Result<bool, SyncError> {
        let row = self
            .connection
            .query_row(
                "SELECT 1 FROM directory WHERE printer_key = ?1",
                [key.to_vec()],
                |_| Ok(()),
            )
            .optional()
            .map_err(store_error)?;
        Ok(row.is_some())
    }

    /// Delete directory rows whose lease expired.
    pub fn purge_expired_directory(&self, now: i64) -> Result<(), SyncError> {
        self.connection
            .execute("DELETE FROM directory WHERE lease_expires_at <= ?1", [now])
            .map_err(store_error)?;
        Ok(())
    }

    /// Live directory headers without ciphertext.
    pub fn directory_headers(&self, now: i64) -> Result<Vec<([u8; 32], usize, i64)>, SyncError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT printer_key, LENGTH(ct), lease_expires_at FROM directory
                 WHERE lease_expires_at > ?1 ORDER BY printer_key",
            )
            .map_err(store_error)?;
        let rows = statement
            .query_map([now], |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .map_err(store_error)?;
        let mut headers = Vec::new();
        for row in rows {
            let (key, len, expiry) = row.map_err(store_error)?;
            headers.push((fixed_32(&key)?, len.max(0) as usize, expiry));
        }
        Ok(headers)
    }

    /// One directory entry by printer key.
    pub fn directory_entry(
        &self,
        key: &[u8; 32],
    ) -> Result<Option<StoredDirectoryEntry>, SyncError> {
        self.connection
            .query_row(
                "SELECT ct, lease_expires_at FROM directory WHERE printer_key = ?1",
                [key.to_vec()],
                |row| {
                    Ok(StoredDirectoryEntry {
                        printer_key: *key,
                        ciphertext: row.get::<_, Vec<u8>>(0)?,
                        lease_expires_at: row.get::<_, i64>(1)?,
                    })
                },
            )
            .optional()
            .map_err(store_error)
    }

    /// Changes after a cursor within a row and byte budget (two-phase: headers
    /// first, then only the selected ciphertexts).
    pub fn changes_since_budget(
        &self,
        since: u64,
        max_count: usize,
        max_bytes: usize,
    ) -> Result<Vec<StoredChange>, SyncError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT cursor, LENGTH(ct) FROM changes WHERE cursor > ?1 ORDER BY cursor LIMIT ?2",
            )
            .map_err(store_error)?;
        let rows = statement
            .query_map(params![to_i64(since)?, to_i64(max_count as u64)?], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(store_error)?;
        let mut selected: Vec<u64> = Vec::new();
        let mut budget = 0usize;
        for row in rows {
            let (cursor, len) = row.map_err(store_error)?;
            let len = len.max(0) as usize;
            if !selected.is_empty() && budget + len > max_bytes {
                break;
            }
            budget += len;
            selected.push(from_i64(cursor)?);
        }
        selected
            .into_iter()
            .map(|cursor| self.change_at_cursor(cursor))
            .collect()
    }

    fn change_at_cursor(&self, cursor: u64) -> Result<StoredChange, SyncError> {
        let row = self
            .connection
            .query_row(
                "SELECT cursor, item, seq, epoch, device, ct, sig FROM changes WHERE cursor = ?1",
                [to_i64(cursor)?],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, Vec<u8>>(5)?,
                        row.get::<_, Vec<u8>>(6)?,
                    ))
                },
            )
            .map_err(store_error)?;
        Ok(StoredChange {
            cursor: from_i64(row.0)?,
            item: row.1.parse()?,
            seq: from_i64(row.2)?,
            epoch: u32::try_from(row.3)
                .map_err(|_| SyncError::Store("negative epoch".to_string()))?,
            device: row.4.parse()?,
            ciphertext: row.5,
            signature: fixed_64(&row.6)?,
        })
    }

    /// Store or replace an item snapshot.
    pub fn put_snapshot(&self, snapshot: &Snapshot) -> Result<(), SyncError> {
        self.connection
            .execute(
                "INSERT INTO snapshots (item, upto_cursor, epoch, ct, sig, device)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                 ON CONFLICT (item) DO UPDATE SET
                     upto_cursor = excluded.upto_cursor,
                     epoch = excluded.epoch,
                     ct = excluded.ct,
                     sig = excluded.sig,
                     device = excluded.device",
                params![
                    snapshot.item.as_str(),
                    to_i64(snapshot.upto_cursor)?,
                    i64::from(snapshot.epoch),
                    snapshot.ciphertext,
                    snapshot.signature.to_vec(),
                    snapshot.device.as_str()
                ],
            )
            .map_err(store_error)?;
        Ok(())
    }

    /// Read an item snapshot.
    pub fn snapshot(&self, item: ItemId) -> Result<Option<Snapshot>, SyncError> {
        self.connection
            .query_row(
                "SELECT upto_cursor, epoch, ct, sig, device FROM snapshots WHERE item = ?1",
                [item.as_str()],
                |row| {
                    Ok((
                        row.get::<_, i64>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, Vec<u8>>(2)?,
                        row.get::<_, Vec<u8>>(3)?,
                        row.get::<_, String>(4)?,
                    ))
                },
            )
            .optional()
            .map_err(store_error)?
            .map(|(cursor, epoch, ciphertext, signature, device)| {
                Ok(Snapshot {
                    item,
                    device: device.parse()?,
                    upto_cursor: from_i64(cursor)?,
                    epoch: u32::try_from(epoch)
                        .map_err(|_| SyncError::Store("negative epoch".into()))?,
                    ciphertext,
                    signature: fixed_64(&signature)?,
                })
            })
            .transpose()
    }

    /// Store one sealed blob chunk with its total chunk count.
    pub fn put_blob(
        &self,
        id: &[u8; 32],
        part: u32,
        parts: u32,
        ciphertext: &[u8],
    ) -> Result<(), SyncError> {
        self.connection
            .execute(
                "INSERT OR REPLACE INTO blobs (id, part, parts, ct) VALUES (?1, ?2, ?3, ?4)",
                params![id.to_vec(), i64::from(part), i64::from(parts), ciphertext],
            )
            .map_err(store_error)?;
        Ok(())
    }

    /// The total chunk count recorded for a blob, when any chunk is stored.
    ///
    /// Every chunk of one blob must agree; a disagreement is a store-level
    /// corruption and is rejected rather than resolved arbitrarily.
    pub fn blob_parts_total(&self, id: &[u8; 32]) -> Result<Option<u32>, SyncError> {
        let mut statement = self
            .connection
            .prepare("SELECT DISTINCT parts FROM blobs WHERE id = ?1")
            .map_err(store_error)?;
        let rows = statement
            .query_map([id.to_vec()], |row| row.get::<_, i64>(0))
            .map_err(store_error)?;
        let mut parts: Option<u32> = None;
        for row in rows {
            let value = row.map_err(store_error)? as u32;
            match parts {
                None => parts = Some(value),
                Some(existing) if existing != value => {
                    return Err(SyncError::InvalidData(
                        "blob chunks disagree on their total count".to_string(),
                    ));
                }
                Some(_) => {}
            }
        }
        Ok(parts)
    }

    /// Read one sealed blob chunk.
    pub fn blob(&self, id: &[u8; 32], part: u32) -> Result<Option<Vec<u8>>, SyncError> {
        self.connection
            .query_row(
                "SELECT ct FROM blobs WHERE id = ?1 AND part = ?2",
                params![id.to_vec(), i64::from(part)],
                |row| row.get::<_, Vec<u8>>(0),
            )
            .optional()
            .map_err(store_error)
    }

    /// All stored chunks of one blob, ordered by part.
    pub fn blob_parts(&self, id: &[u8; 32]) -> Result<Vec<(u32, Vec<u8>)>, SyncError> {
        let mut statement = self
            .connection
            .prepare("SELECT part, ct FROM blobs WHERE id = ?1 ORDER BY part")
            .map_err(store_error)?;
        let rows = statement
            .query_map([id.to_vec()], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?))
            })
            .map_err(store_error)?;
        let mut chunks = Vec::new();
        for row in rows {
            let (part, ciphertext) = row.map_err(store_error)?;
            chunks.push((
                u32::try_from(part).map_err(|_| SyncError::Store("negative part".to_string()))?,
                ciphertext,
            ));
        }
        Ok(chunks)
    }

    /// Store or refresh a printer directory entry.
    pub fn put_directory(&self, entry: &StoredDirectoryEntry) -> Result<(), SyncError> {
        self.connection
            .execute(
                "INSERT INTO directory (printer_key, ct, lease_expires_at)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT (printer_key) DO UPDATE SET
                     ct = excluded.ct,
                     lease_expires_at = excluded.lease_expires_at",
                params![
                    entry.printer_key.to_vec(),
                    entry.ciphertext,
                    entry.lease_expires_at
                ],
            )
            .map_err(store_error)?;
        Ok(())
    }

    /// Directory entries whose lease has not expired.
    pub fn directory(&self, now: i64) -> Result<Vec<StoredDirectoryEntry>, SyncError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT printer_key, ct, lease_expires_at FROM directory
                 WHERE lease_expires_at > ?1 ORDER BY printer_key",
            )
            .map_err(store_error)?;
        let rows = statement
            .query_map([now], |row| {
                Ok((
                    row.get::<_, Vec<u8>>(0)?,
                    row.get::<_, Vec<u8>>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .map_err(store_error)?;
        let mut entries = Vec::new();
        for row in rows {
            let (key, ciphertext, expires) = row.map_err(store_error)?;
            entries.push(StoredDirectoryEntry {
                printer_key: fixed_32(&key)?,
                ciphertext,
                lease_expires_at: expires,
            });
        }
        Ok(entries)
    }

    /// Store a verified roster record.
    pub fn put_roster_record(&self, stored: &StoredRecord) -> Result<(), SyncError> {
        self.connection
            .execute(
                "INSERT INTO roster (device, record, sig) VALUES (?1, ?2, ?3)
                 ON CONFLICT (device) DO UPDATE SET
                     record = excluded.record,
                     sig = excluded.sig",
                params![
                    stored.record.device.as_str(),
                    stored.record.canonical_bytes()?,
                    stored.signature.to_vec()
                ],
            )
            .map_err(store_error)?;
        Ok(())
    }

    /// The highest sequence number stored for one item and device.
    pub fn last_seq(&self, item: ItemId, device: DeviceId) -> Result<Option<u64>, SyncError> {
        let watermark = self
            .connection
            .query_row(
                "SELECT seq FROM seq_watermarks WHERE item = ?1 AND device = ?2",
                params![item.as_str(), device.as_str()],
                |row| row.get::<_, i64>(0),
            )
            .optional()
            .map_err(store_error)?;
        let value = match watermark {
            Some(value) => Some(value),
            None => self
                .connection
                .query_row(
                    "SELECT MAX(seq) FROM changes WHERE item = ?1 AND device = ?2",
                    params![item.as_str(), device.as_str()],
                    |row| row.get::<_, Option<i64>>(0),
                )
                .map_err(store_error)?,
        };
        value
            .map(|value| {
                u64::try_from(value).map_err(|_| SyncError::Store("negative seq".to_string()))
            })
            .transpose()
    }

    /// Delete changes with a cursor at or below %%cursor%% (covered by a snapshot).
    pub fn drop_changes_upto(&self, cursor: u64) -> Result<usize, SyncError> {
        self.connection
            .execute("DELETE FROM changes WHERE cursor <= ?1", [to_i64(cursor)?])
            .map_err(store_error)
    }

    /// One stored roster record.
    pub fn roster_record(&self, device: DeviceId) -> Result<Option<StoredRecord>, SyncError> {
        let records = self.roster()?;
        Ok(records
            .into_iter()
            .find(|stored| stored.record.device == device))
    }

    /// All stored roster records.
    pub fn roster(&self) -> Result<Vec<StoredRecord>, SyncError> {
        let mut statement = self
            .connection
            .prepare("SELECT record, sig FROM roster ORDER BY device")
            .map_err(store_error)?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?))
            })
            .map_err(store_error)?;
        let mut records = Vec::new();
        for row in rows {
            let (record, signature) = row.map_err(store_error)?;
            records.push(StoredRecord {
                record: decode_record(&record)?,
                signature: fixed_64(&signature)?,
            });
        }
        Ok(records)
    }

    /// Record a device's snapshot acknowledgement.
    pub fn ack_snapshot(
        &self,
        item: ItemId,
        device: DeviceId,
        upto_cursor: u64,
    ) -> Result<(), SyncError> {
        self.connection
            .execute(
                "INSERT INTO snapshot_acks (item, device, upto_cursor) VALUES (?1, ?2, ?3)
                 ON CONFLICT (item, device) DO UPDATE SET
                     upto_cursor = MAX(upto_cursor, excluded.upto_cursor)",
                params![item.as_str(), device.as_str(), to_i64(upto_cursor)?],
            )
            .map_err(store_error)?;
        Ok(())
    }

    /// All snapshot acknowledgements for an item.
    pub fn acks_for_item(&self, item: ItemId) -> Result<Vec<(DeviceId, u64)>, SyncError> {
        let mut statement = self
            .connection
            .prepare("SELECT device, upto_cursor FROM snapshot_acks WHERE item = ?1")
            .map_err(store_error)?;
        let rows = statement
            .query_map([item.as_str()], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })
            .map_err(store_error)?;
        let mut acks = Vec::new();
        for row in rows {
            let (device, cursor) = row.map_err(store_error)?;
            acks.push((device.parse()?, from_i64(cursor)?));
        }
        Ok(acks)
    }

    /// All stored item snapshots.
    pub fn snapshots(&self) -> Result<Vec<Snapshot>, SyncError> {
        let mut statement = self
            .connection
            .prepare(
                "SELECT item, upto_cursor, epoch, ct, sig, device FROM snapshots ORDER BY item",
            )
            .map_err(store_error)?;
        let rows = statement
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, Vec<u8>>(3)?,
                    row.get::<_, Vec<u8>>(4)?,
                    row.get::<_, String>(5)?,
                ))
            })
            .map_err(store_error)?;
        let mut snapshots = Vec::new();
        for row in rows {
            let (item, cursor, epoch, ciphertext, signature, device) = row.map_err(store_error)?;
            snapshots.push(Snapshot {
                item: item.parse()?,
                device: device.parse()?,
                upto_cursor: from_i64(cursor)?,
                epoch: u32::try_from(epoch)
                    .map_err(|_| SyncError::Store("negative epoch".to_string()))?,
                ciphertext,
                signature: fixed_64(&signature)?,
            });
        }
        Ok(snapshots)
    }

    /// Delete changes for one item at or below a cursor.
    pub fn drop_changes_for_item_upto(
        &self,
        item: ItemId,
        cursor: u64,
    ) -> Result<usize, SyncError> {
        self.connection
            .execute(
                "DELETE FROM changes WHERE item = ?1 AND cursor <= ?2",
                params![item.as_str(), to_i64(cursor)?],
            )
            .map_err(store_error)
    }

    /// Number of distinct items stored (changes or snapshots).
    pub fn item_count(&self) -> Result<usize, SyncError> {
        let row = self
            .connection
            .query_row(
                "SELECT COUNT(*) FROM (
                     SELECT item FROM changes UNION SELECT item FROM snapshots
                 )",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map_err(store_error)?;
        Ok(row as usize)
    }

    /// Total stored blob ciphertext bytes.
    pub fn blob_bytes(&self) -> Result<u64, SyncError> {
        let row = self
            .connection
            .query_row(
                "SELECT COALESCE(SUM(LENGTH(ct)), 0) FROM blobs",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map_err(store_error)?;
        Ok(row.max(0) as u64)
    }

    /// Number of live directory rows.
    pub fn directory_count(&self) -> Result<usize, SyncError> {
        let row = self
            .connection
            .query_row("SELECT COUNT(*) FROM directory", [], |row| {
                row.get::<_, i64>(0)
            })
            .map_err(store_error)?;
        Ok(row as usize)
    }

    /// Reserve a local counter block; blocks are never reused.
    pub fn reserve_counter_block(
        &self,
        key: &[u8; 32],
        size: u32,
    ) -> Result<StoredCounterBlock, SyncError> {
        if size == 0 || size > 10_000 {
            return Err(SyncError::InvalidData(format!(
                "counter block size {size} is outside 1..=10000"
            )));
        }
        let start = self
            .connection
            .query_row(
                "SELECT COALESCE(MAX(start + size), 0) FROM counters WHERE key = ?1",
                [key.to_vec()],
                |row| row.get::<_, i64>(0),
            )
            .map_err(store_error)?;
        let start =
            u64::try_from(start).map_err(|_| SyncError::Store("negative counter".to_string()))?;
        self.connection
            .execute(
                "INSERT INTO counters (key, start, size) VALUES (?1, ?2, ?3)",
                params![key.to_vec(), to_i64(start)?, i64::from(size)],
            )
            .map_err(store_error)?;
        Ok(StoredCounterBlock {
            key: *key,
            start,
            size,
        })
    }
}

fn decode_record(bytes: &[u8]) -> Result<DeviceRecord, SyncError> {
    crate::codec::decode_record(bytes)
}

/// The lock file path of a hub database: `<database>.lock`.
fn hub_lock_path(database: &Path) -> std::path::PathBuf {
    let mut name = database.as_os_str().to_owned();
    name.push(".lock");
    std::path::PathBuf::from(name)
}

/// Why a lock file with this owner is refused for the effective user, if it is.
#[cfg(unix)]
fn lock_owner_problem(owner: u32, effective_user: u32) -> Option<&'static str> {
    (owner != effective_user).then_some("the lock file is owned by another user")
}

fn acquire_hub_lock(database: &Path) -> Result<std::fs::File, SyncError> {
    let path = hub_lock_path(database);
    let refuse = |reason: &dyn std::fmt::Display| {
        SyncError::Store(format!(
            "cannot lock `{}`: {reason}; a hub store needs an exclusive lock",
            path.display()
        ))
    };
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // A symbolic link in the last component is refused, and a FIFO swapped
        // in never blocks the open.
        let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
        options.mode(0o600).custom_flags(flags.bits().cast_signed());
    }
    let file = options.open(&path).map_err(|error| refuse(&error))?;
    let metadata = file.metadata().map_err(|error| refuse(&error))?;
    if !metadata.is_file() {
        return Err(refuse(&"the lock path is not a regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Some(problem) =
            lock_owner_problem(metadata.uid(), rustix::process::geteuid().as_raw())
        {
            return Err(refuse(&problem));
        }
    }
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => Err(SyncError::Store(format!(
            "another hub process holds `{}`",
            path.display()
        ))),
        Err(std::fs::TryLockError::Error(error)) => Err(refuse(&error)),
    }
}

fn store_error(error: rusqlite::Error) -> SyncError {
    SyncError::Store(error.to_string())
}

fn to_i64(value: u64) -> Result<i64, SyncError> {
    i64::try_from(value).map_err(|_| SyncError::Store(format!("value {value} overflows i64")))
}

fn from_i64(value: i64) -> Result<u64, SyncError> {
    u64::try_from(value).map_err(|_| SyncError::Store(format!("negative value {value}")))
}

fn fixed_32(bytes: &[u8]) -> Result<[u8; 32], SyncError> {
    bytes
        .try_into()
        .map_err(|_| SyncError::Store("expected 32 bytes".to_string()))
}

fn fixed_64(bytes: &[u8]) -> Result<[u8; 64], SyncError> {
    bytes
        .try_into()
        .map_err(|_| SyncError::Store("expected 64 bytes".to_string()))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::codec::Role;
    use crate::crypto::DeviceKeys;
    use crate::ids::WorkspaceId;

    fn store() -> Store {
        Store::open_in_memory().unwrap()
    }

    #[test]
    fn meta_round_trips_and_overwrites() {
        let store = store();
        assert!(store.meta("workspace").unwrap().is_none());
        store.set_meta("workspace", b"value").unwrap();
        assert_eq!(store.meta("workspace").unwrap().unwrap(), b"value");
        store.set_meta("workspace", b"next").unwrap();
        assert_eq!(store.meta("workspace").unwrap().unwrap(), b"next");
    }

    #[test]
    fn changes_are_ordered_and_idempotent() {
        let store = store();
        let item = ItemId::random();
        let device = DeviceId::random();
        let first = store
            .append_change(item, 1, 1, device, b"one", &[1u8; 64])
            .unwrap();
        let second = store
            .append_change(item, 2, 1, device, b"two", &[2u8; 64])
            .unwrap();
        assert!(first < second);
        assert_eq!(
            store
                .append_change(item, 1, 1, device, b"one", &[1u8; 64])
                .unwrap(),
            first
        );
        assert_eq!(store.latest_cursor().unwrap(), second);
        let changes = store.changes_since(first, 10).unwrap();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].ciphertext, b"two");
        assert_eq!(changes[0].seq, 2);
        assert!(store.changes_since(second, 10).unwrap().is_empty());
    }

    #[test]
    fn snapshots_round_trip_and_replace() {
        let store = store();
        let item = ItemId::random();
        let first = Snapshot {
            item,
            device: DeviceId::random(),
            upto_cursor: 5,
            epoch: 1,
            ciphertext: b"snapshot".to_vec(),
            signature: [1u8; 64],
        };
        store.put_snapshot(&first).unwrap();
        assert_eq!(store.snapshot(item).unwrap().unwrap(), first);
        let second = Snapshot {
            upto_cursor: 9,
            ciphertext: b"new".to_vec(),
            signature: [2u8; 64],
            ..first
        };
        store.put_snapshot(&second).unwrap();
        assert_eq!(store.snapshot(item).unwrap().unwrap(), second);
    }

    #[test]
    fn blobs_round_trip() {
        let store = store();
        let id = [7u8; 32];
        assert!(store.blob(&id, 0).unwrap().is_none());
        store.put_blob(&id, 0, 1, b"sealed").unwrap();
        assert_eq!(store.blob(&id, 0).unwrap().unwrap(), b"sealed");
        assert_eq!(
            store.blob_parts(&id).unwrap(),
            vec![(0, b"sealed".to_vec())]
        );
    }

    #[test]
    fn directory_entries_expire() {
        let store = store();
        let now = 1_730_000_000;
        store
            .put_directory(&StoredDirectoryEntry {
                printer_key: [1u8; 32],
                ciphertext: b"printer".to_vec(),
                lease_expires_at: now + 60,
            })
            .unwrap();
        assert_eq!(store.directory(now).unwrap().len(), 1);
        assert!(store.directory(now + 60).unwrap().is_empty());
    }

    #[test]
    fn roster_records_round_trip() {
        let store = store();
        let admin = DeviceKeys::random();
        let record = DeviceRecord {
            workspace: WorkspaceId::random(),
            device: DeviceId::random(),
            ed25519: admin.ed25519_public(),
            x25519: admin.x25519_public(),
            role: Role::Admin,
            added_at: 1_730_000_000,
        };
        let signature = record.sign(&admin).unwrap();
        store
            .put_roster_record(&StoredRecord {
                record: record.clone(),
                signature,
            })
            .unwrap();
        let stored = store.roster().unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].record, record);
        assert_eq!(stored[0].signature, signature);
    }

    #[test]
    fn counter_blocks_never_repeat() {
        let store = store();
        let key = [9u8; 32];
        let first = store.reserve_counter_block(&key, 100).unwrap();
        assert_eq!(first.start, 0);
        let second = store.reserve_counter_block(&key, 100).unwrap();
        assert_eq!(second.start, 100);
        let other = store.reserve_counter_block(&[8u8; 32], 10).unwrap();
        assert_eq!(other.start, 0);
        assert!(store.reserve_counter_block(&key, 0).is_err());
    }

    #[test]
    fn legacy_snapshots_table_is_migrated_on_open() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("legacy.db");
        {
            let connection = rusqlite::Connection::open(&path).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE snapshots (
                         item TEXT PRIMARY KEY,
                         upto_cursor INTEGER NOT NULL,
                         epoch INTEGER NOT NULL,
                         ct BLOB NOT NULL,
                         sig BLOB NOT NULL
                     );
                     INSERT INTO snapshots VALUES ('legacy', 1, 1, X'', X'');",
                )
                .unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert!(store.snapshot_headers().unwrap().is_empty());
    }

    #[test]
    fn reopening_a_file_store_keeps_data() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("sync.db");
        let item = ItemId::random();
        {
            let store = Store::open(&path).unwrap();
            store.set_meta("k", b"v").unwrap();
            store
                .append_change(item, 1, 1, DeviceId::random(), b"ct", &[0u8; 64])
                .unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(store.meta("k").unwrap().unwrap(), b"v");
        assert_eq!(store.latest_cursor().unwrap(), 1);
    }

    #[test]
    fn set_metas_writes_all_values_or_none() {
        let store = store();
        store.set_metas(&[("a", b"1"), ("b", b"2")]).unwrap();
        assert_eq!(store.meta("a").unwrap().as_deref(), Some(&b"1"[..]));
        assert_eq!(store.meta("b").unwrap().as_deref(), Some(&b"2"[..]));
        store.fail_meta_writes_for_test("b");
        assert!(store.set_metas(&[("a", b"3"), ("b", b"4")]).is_err());
        assert_eq!(store.meta("a").unwrap().as_deref(), Some(&b"1"[..]));
        assert_eq!(store.meta("b").unwrap().as_deref(), Some(&b"2"[..]));
    }

    #[test]
    fn a_second_hub_open_of_the_same_database_fails_while_the_first_is_open() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("hub.sqlite");
        let lock = dir.path().join("hub.sqlite.lock");
        let first = Store::open_hub(&database).unwrap();
        let error = Store::open_hub(&database).unwrap_err().to_string();
        assert!(error.contains("another hub process holds"), "{error}");
        assert!(error.contains("hub.sqlite.lock"), "{error}");
        drop(first);
        assert!(lock.exists(), "the lock file is left in place");
        let second = Store::open_hub(&database).unwrap();
        assert!(lock.exists());
        drop(second);
    }

    #[test]
    fn a_plain_open_of_a_hub_database_takes_no_lock() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("hub.sqlite");
        let client = Store::open(&database).unwrap();
        assert!(
            !dir.path().join("hub.sqlite.lock").exists(),
            "Store::open creates no lock file"
        );
        // A plain open neither holds nor is blocked by the hub lock.
        let hub = Store::open_hub(&database).unwrap();
        let other_client = Store::open(&database).unwrap();
        drop((client, hub, other_client));
    }

    #[test]
    fn a_leftover_lock_file_is_reused_and_not_truncated() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("hub.sqlite");
        let lock = dir.path().join("hub.sqlite.lock");
        std::fs::write(&lock, b"left over").unwrap();
        let hub = Store::open_hub(&database).unwrap();
        // Read once the lock is let go: Windows locks are mandatory, so a held lock file cannot
        // be read. A truncation would still show afterwards.
        drop(hub);
        assert_eq!(std::fs::read(&lock).unwrap(), b"left over");
    }

    #[cfg(unix)]
    #[test]
    fn the_hub_lock_file_has_mode_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("hub.sqlite");
        let _hub = Store::open_hub(&database).unwrap();
        let mode = std::fs::metadata(dir.path().join("hub.sqlite.lock"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_hub_lock_that_cannot_be_created_fails_closed() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("hub.sqlite");
        // A directory where the lock file belongs cannot be opened as a file.
        std::fs::create_dir(dir.path().join("hub.sqlite.lock")).unwrap();
        let error = Store::open_hub(&database).unwrap_err().to_string();
        assert!(error.contains("cannot lock"), "{error}");
        assert!(error.contains("needs an exclusive lock"), "{error}");
        assert!(
            !database.exists(),
            "the database is not opened without the lock"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_hub_lock_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("hub.sqlite");
        let target = dir.path().join("elsewhere");
        std::fs::write(&target, b"").unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join("hub.sqlite.lock")).unwrap();
        let error = Store::open_hub(&database).unwrap_err().to_string();
        assert!(error.contains("cannot lock"), "{error}");
        assert!(
            !database.exists(),
            "the database is not opened without the lock"
        );
        // A dangling link is refused too, and nothing is created at its target.
        std::fs::remove_file(&target).unwrap();
        assert!(Store::open_hub(&database).is_err());
        assert!(!target.exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_fifo_at_the_hub_lock_path_is_refused_without_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("hub.sqlite");
        let lock = dir.path().join("hub.sqlite.lock");
        let made = std::process::Command::new("mkfifo")
            .arg(&lock)
            .status()
            .unwrap();
        assert!(made.success());
        let error = Store::open_hub(&database).unwrap_err().to_string();
        assert!(error.contains("not a regular file"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn the_lock_owner_must_be_the_effective_user() {
        assert_eq!(lock_owner_problem(501, 501), None);
        assert_eq!(
            lock_owner_problem(0, 501),
            Some("the lock file is owned by another user")
        );
        assert!(lock_owner_problem(501, 0).is_some());
    }

    #[cfg(unix)]
    #[test]
    fn a_hub_lock_file_owned_by_another_user_is_refused() {
        // Only root can create a file owned by someone else; elsewhere the
        // check is covered by the owner comparison against the effective user.
        if rustix::process::geteuid().as_raw() != 0 {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("hub.sqlite");
        let lock = dir.path().join("hub.sqlite.lock");
        std::fs::write(&lock, b"").unwrap();
        std::os::unix::fs::chown(&lock, Some(65534), None).unwrap();
        let error = Store::open_hub(&database).unwrap_err().to_string();
        assert!(error.contains("owned by another user"), "{error}");
    }
}
