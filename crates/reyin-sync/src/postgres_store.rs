//! Postgres backend for the hub (feature %%hub-postgres%%).
//!
//! The SaaS hub stores the same opaque rows as the SQLite backend: the hub core
//! never parses item contents, so parity is a matter of identical SQL semantics.
//! A single synchronous connection guarded by a mutex keeps the hub core
//! backend-neutral; a production deployment can add a connection pool behind the
//! same %%HubStore%% trait.

use std::sync::Mutex;

use postgres::{Client, NoTls};

use crate::error::SyncError;
use crate::hub::HubStore;
use crate::ids::{DeviceId, ItemId};
use crate::store::{
    Snapshot, StoredChange, StoredCounterBlock, StoredDirectoryEntry, StoredRecord,
};

/// A Postgres-backed hub store.
pub struct PostgresStore {
    client: Mutex<Client>,
}

impl std::fmt::Debug for PostgresStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("PostgresStore(..)")
    }
}

impl PostgresStore {
    /// Connect and create the schema if needed.
    pub fn connect(url: &str) -> Result<Self, SyncError> {
        let mut client = Client::connect(url, NoTls)
            .map_err(|error| SyncError::Store(format!("postgres connect: {error}")))?;
        client
            .batch_execute(SCHEMA)
            .map_err(|error| SyncError::Store(format!("postgres schema: {error}")))?;
        // Migrate databases created before snapshots carried the uploader device.
        client
            .batch_execute(
                "ALTER TABLE snapshots ADD COLUMN IF NOT EXISTS device TEXT NOT NULL DEFAULT '';
                 DELETE FROM snapshots WHERE device = '';
                 ALTER TABLE blobs ADD COLUMN IF NOT EXISTS parts BIGINT NOT NULL DEFAULT 0;
                 UPDATE blobs SET parts = (SELECT COUNT(*) FROM blobs b WHERE b.id = blobs.id)
                     WHERE parts = 0;",
            )
            .map_err(|error| SyncError::Store(format!("postgres migration: {error}")))?;
        Ok(Self {
            client: Mutex::new(client),
        })
    }

    /// Drop all hub tables (tests only; never used by the server).
    pub fn reset(url: &str) -> Result<(), SyncError> {
        let mut client = Client::connect(url, NoTls)
            .map_err(|error| SyncError::Store(format!("postgres connect: {error}")))?;
        client
            .batch_execute(
                "DROP TABLE IF EXISTS meta, changes, snapshots, blobs, directory, roster, counters, seq_watermarks, snapshot_acks",
            )
            .map_err(|error| SyncError::Store(format!("postgres reset: {error}")))?;
        client
            .batch_execute(SCHEMA)
            .map_err(|error| SyncError::Store(format!("postgres schema: {error}")))?;
        Ok(())
    }
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta (
    key TEXT PRIMARY KEY,
    value BYTEA NOT NULL
);
CREATE TABLE IF NOT EXISTS changes (
    cursor BIGSERIAL PRIMARY KEY,
    item TEXT NOT NULL,
    seq BIGINT NOT NULL,
    epoch BIGINT NOT NULL,
    device TEXT NOT NULL,
    ct BYTEA NOT NULL,
    sig BYTEA NOT NULL,
    UNIQUE (item, seq, device)
);
CREATE TABLE IF NOT EXISTS snapshots (
    item TEXT PRIMARY KEY,
    upto_cursor BIGINT NOT NULL,
    epoch BIGINT NOT NULL,
    ct BYTEA NOT NULL,
    sig BYTEA NOT NULL,
    device TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS seq_watermarks (
    item TEXT NOT NULL,
    device TEXT NOT NULL,
    seq BIGINT NOT NULL,
    PRIMARY KEY (item, device)
);
CREATE TABLE IF NOT EXISTS snapshot_acks (
    item TEXT NOT NULL,
    device TEXT NOT NULL,
    upto_cursor BIGINT NOT NULL,
    PRIMARY KEY (item, device)
);
CREATE TABLE IF NOT EXISTS blobs (
    id BYTEA NOT NULL,
    part BIGINT NOT NULL,
    parts BIGINT NOT NULL DEFAULT 0,
    ct BYTEA NOT NULL,
    PRIMARY KEY (id, part)
);
CREATE TABLE IF NOT EXISTS directory (
    printer_key BYTEA PRIMARY KEY,
    ct BYTEA NOT NULL,
    lease_expires_at BIGINT NOT NULL
);
CREATE TABLE IF NOT EXISTS roster (
    device TEXT PRIMARY KEY,
    record BYTEA NOT NULL,
    sig BYTEA NOT NULL
);
CREATE TABLE IF NOT EXISTS counters (
    key BYTEA NOT NULL,
    start BIGINT NOT NULL,
    size BIGINT NOT NULL,
    PRIMARY KEY (key, start)
);
";

fn store_error(error: postgres::Error) -> SyncError {
    SyncError::Store(error.to_string())
}

fn to_i64(value: u64) -> Result<i64, SyncError> {
    i64::try_from(value).map_err(|_| SyncError::Store("value overflows i64".to_string()))
}

fn from_i64(value: i64) -> Result<u64, SyncError> {
    u64::try_from(value).map_err(|_| SyncError::Store("negative value".to_string()))
}

impl HubStore for PostgresStore {
    fn meta(&self, key: &str) -> Result<Option<Vec<u8>>, SyncError> {
        let mut client = self.client.lock().expect("postgres lock");
        let row = client
            .query_opt("SELECT value FROM meta WHERE key = $1", &[&key])
            .map_err(store_error)?;
        Ok(row.map(|row| row.get::<_, Vec<u8>>(0)))
    }

    fn remove_meta(&self, key: &str) -> Result<(), SyncError> {
        let mut client = self.client.lock().expect("postgres lock");
        client
            .execute("DELETE FROM meta WHERE key = $1", &[&key])
            .map_err(store_error)?;
        Ok(())
    }

    fn set_meta(&self, key: &str, value: &[u8]) -> Result<(), SyncError> {
        let mut client = self.client.lock().expect("postgres lock");
        client
            .execute(
                "INSERT INTO meta (key, value) VALUES ($1, $2)
                 ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
                &[&key, &value],
            )
            .map_err(store_error)?;
        Ok(())
    }

    fn roster(&self) -> Result<Vec<StoredRecord>, SyncError> {
        let mut client = self.client.lock().expect("postgres lock");
        let rows = client
            .query("SELECT record, sig FROM roster ORDER BY device", &[])
            .map_err(store_error)?;
        let mut records = Vec::new();
        for row in rows {
            let record: Vec<u8> = row.get(0);
            let signature: Vec<u8> = row.get(1);
            records.push(StoredRecord {
                record: crate::codec::decode_record(&record)?,
                signature: signature.try_into().map_err(|_| {
                    SyncError::Store("roster signature has the wrong length".to_string())
                })?,
            });
        }
        Ok(records)
    }

    fn put_roster_record(&self, stored: &StoredRecord) -> Result<(), SyncError> {
        let mut client = self.client.lock().expect("postgres lock");
        client
            .execute(
                "INSERT INTO roster (device, record, sig) VALUES ($1, $2, $3)
                 ON CONFLICT (device) DO UPDATE SET record = EXCLUDED.record, sig = EXCLUDED.sig",
                &[
                    &stored.record.device.as_str(),
                    &stored.record.canonical_bytes()?,
                    &stored.signature.to_vec(),
                ],
            )
            .map_err(store_error)?;
        Ok(())
    }

    fn last_seq(&self, item: ItemId, device: DeviceId) -> Result<Option<u64>, SyncError> {
        let mut client = self.client.lock().expect("postgres lock");
        let row = client
            .query_one(
                "SELECT MAX(seq) FROM changes WHERE item = $1 AND device = $2",
                &[&item.as_str(), &device.as_str()],
            )
            .map_err(store_error)?;
        let _ = row;
        let watermark = client
            .query_opt(
                "SELECT seq FROM seq_watermarks WHERE item = $1 AND device = $2",
                &[&item.as_str(), &device.as_str()],
            )
            .map_err(store_error)?;
        if let Some(row) = watermark {
            return from_i64(row.get::<_, i64>(0)).map(Some);
        }
        let row = client
            .query_one(
                "SELECT MAX(seq) FROM changes WHERE item = $1 AND device = $2",
                &[&item.as_str(), &device.as_str()],
            )
            .map_err(store_error)?;
        let value: Option<i64> = row.get(0);
        value.map(from_i64).transpose()
    }

    fn append_change(
        &self,
        item: ItemId,
        seq: u64,
        epoch: u32,
        device: DeviceId,
        ciphertext: &[u8],
        signature: &[u8; 64],
    ) -> Result<u64, SyncError> {
        let mut client = self.client.lock().expect("postgres lock");
        client
            .execute(
                "INSERT INTO changes (item, seq, epoch, device, ct, sig)
                 VALUES ($1, $2, $3, $4, $5, $6)
                 ON CONFLICT (item, seq, device) DO NOTHING",
                &[
                    &item.as_str(),
                    &to_i64(seq)?,
                    &i64::from(epoch),
                    &device.as_str(),
                    &ciphertext,
                    &signature.to_vec(),
                ],
            )
            .map_err(store_error)?;
        client
            .execute(
                "INSERT INTO seq_watermarks (item, device, seq) VALUES ($1, $2, $3)
                 ON CONFLICT (item, device) DO UPDATE SET seq = GREATEST(seq_watermarks.seq, EXCLUDED.seq)",
                &[&item.as_str(), &device.as_str(), &to_i64(seq)?],
            )
            .map_err(store_error)?;
        let row = client
            .query_one(
                "SELECT cursor FROM changes WHERE item = $1 AND seq = $2 AND device = $3",
                &[&item.as_str(), &to_i64(seq)?, &device.as_str()],
            )
            .map_err(store_error)?;
        from_i64(row.get::<_, i64>(0))
    }

    fn latest_cursor(&self) -> Result<u64, SyncError> {
        let mut client = self.client.lock().expect("postgres lock");
        let row = client
            .query_one("SELECT COALESCE(MAX(cursor), 0) FROM changes", &[])
            .map_err(store_error)?;
        from_i64(row.get::<_, i64>(0))
    }

    fn changes_since(&self, since: u64, limit: usize) -> Result<Vec<StoredChange>, SyncError> {
        let mut client = self.client.lock().expect("postgres lock");
        let rows = client
            .query(
                "SELECT cursor, item, seq, epoch, device, ct, sig
                 FROM changes WHERE cursor > $1 ORDER BY cursor LIMIT $2",
                &[&to_i64(since)?, &(limit as i64)],
            )
            .map_err(store_error)?;
        let mut changes = Vec::new();
        for row in rows {
            let item: String = row.get(1);
            let device: String = row.get(4);
            let signature: Vec<u8> = row.get(6);
            changes.push(StoredChange {
                cursor: from_i64(row.get(0))?,
                item: item.parse()?,
                seq: from_i64(row.get(2))?,
                epoch: u32::try_from(row.get::<_, i64>(3))
                    .map_err(|_| SyncError::Store("negative epoch".to_string()))?,
                device: device.parse()?,
                ciphertext: row.get(5),
                signature: signature.try_into().map_err(|_| {
                    SyncError::Store("change signature has the wrong length".to_string())
                })?,
            });
        }
        Ok(changes)
    }

    fn put_snapshot(&self, snapshot: &Snapshot) -> Result<(), SyncError> {
        let mut client = self.client.lock().expect("postgres lock");
        client
            .execute(
                "INSERT INTO snapshots (item, upto_cursor, epoch, ct, sig, device)
                 VALUES ($1, $2, $3, $4, $5, $6)
                 ON CONFLICT (item) DO UPDATE SET
                     upto_cursor = EXCLUDED.upto_cursor,
                     epoch = EXCLUDED.epoch,
                     ct = EXCLUDED.ct,
                     sig = EXCLUDED.sig,
                     device = EXCLUDED.device",
                &[
                    &snapshot.item.as_str(),
                    &to_i64(snapshot.upto_cursor)?,
                    &i64::from(snapshot.epoch),
                    &snapshot.ciphertext,
                    &snapshot.signature.to_vec(),
                    &snapshot.device.as_str(),
                ],
            )
            .map_err(store_error)?;
        Ok(())
    }

    fn drop_changes_upto(&self, cursor: u64) -> Result<usize, SyncError> {
        let mut client = self.client.lock().expect("postgres lock");
        let count = client
            .execute(
                "DELETE FROM changes WHERE cursor <= $1",
                &[&to_i64(cursor)?],
            )
            .map_err(store_error)?;
        Ok(count as usize)
    }

    fn put_blob(
        &self,
        id: &[u8; 32],
        part: u32,
        parts: u32,
        ciphertext: &[u8],
    ) -> Result<(), SyncError> {
        let mut client = self.client.lock().expect("postgres lock");
        client
            .execute(
                "INSERT INTO blobs (id, part, parts, ct) VALUES ($1, $2, $3, $4)
                 ON CONFLICT (id, part) DO UPDATE SET parts = EXCLUDED.parts, ct = EXCLUDED.ct",
                &[
                    &id.to_vec(),
                    &i64::from(part),
                    &i64::from(parts),
                    &ciphertext,
                ],
            )
            .map_err(store_error)?;
        Ok(())
    }

    fn blob_parts_total(&self, id: &[u8; 32]) -> Result<Option<u32>, SyncError> {
        let mut client = self.client.lock().expect("postgres lock");
        let rows = client
            .query(
                "SELECT DISTINCT parts FROM blobs WHERE id = $1",
                &[&id.to_vec()],
            )
            .map_err(store_error)?;
        let mut total: Option<u32> = None;
        for row in rows {
            let value: i64 = row.get(0);
            let value = value as u32;
            match total {
                None => total = Some(value),
                Some(existing) if existing != value => {
                    return Err(SyncError::InvalidData(
                        "blob chunks disagree on their total count".to_string(),
                    ));
                }
                Some(_) => {}
            }
        }
        Ok(total)
    }

    fn blob_parts(&self, id: &[u8; 32]) -> Result<Vec<(u32, Vec<u8>)>, SyncError> {
        let mut client = self.client.lock().expect("postgres lock");
        let rows = client
            .query(
                "SELECT part, ct FROM blobs WHERE id = $1 ORDER BY part",
                &[&id.to_vec()],
            )
            .map_err(store_error)?;
        let mut chunks = Vec::new();
        for row in rows {
            chunks.push((
                u32::try_from(row.get::<_, i64>(0))
                    .map_err(|_| SyncError::Store("negative part".to_string()))?,
                row.get(1),
            ));
        }
        Ok(chunks)
    }

    fn put_directory(&self, entry: &StoredDirectoryEntry) -> Result<(), SyncError> {
        let mut client = self.client.lock().expect("postgres lock");
        client
            .execute(
                "INSERT INTO directory (printer_key, ct, lease_expires_at)
                 VALUES ($1, $2, $3)
                 ON CONFLICT (printer_key) DO UPDATE SET
                     ct = EXCLUDED.ct,
                     lease_expires_at = EXCLUDED.lease_expires_at",
                &[
                    &entry.printer_key.to_vec(),
                    &entry.ciphertext,
                    &entry.lease_expires_at,
                ],
            )
            .map_err(store_error)?;
        Ok(())
    }

    fn directory(&self, now: i64) -> Result<Vec<StoredDirectoryEntry>, SyncError> {
        let mut client = self.client.lock().expect("postgres lock");
        let rows = client
            .query(
                "SELECT printer_key, ct, lease_expires_at FROM directory
                 WHERE lease_expires_at > $1 ORDER BY printer_key",
                &[&now],
            )
            .map_err(store_error)?;
        let mut entries = Vec::new();
        for row in rows {
            let key: Vec<u8> = row.get(0);
            entries.push(StoredDirectoryEntry {
                printer_key: key.try_into().map_err(|_| {
                    SyncError::Store("printer key has the wrong length".to_string())
                })?,
                ciphertext: row.get(1),
                lease_expires_at: row.get(2),
            });
        }
        Ok(entries)
    }

    fn item_count(&self) -> Result<usize, SyncError> {
        let mut client = self.client.lock().expect("postgres lock");
        let row = client
            .query_one(
                "SELECT COUNT(*) FROM (
                     SELECT item FROM changes UNION SELECT item FROM snapshots
                 ) AS items",
                &[],
            )
            .map_err(store_error)?;
        Ok(row.get::<_, i64>(0) as usize)
    }

    fn blob_bytes(&self) -> Result<u64, SyncError> {
        let mut client = self.client.lock().expect("postgres lock");
        let row = client
            .query_one("SELECT COALESCE(SUM(LENGTH(ct)), 0) FROM blobs", &[])
            .map_err(store_error)?;
        Ok(row.get::<_, i64>(0).max(0) as u64)
    }

    fn directory_count(&self) -> Result<usize, SyncError> {
        let mut client = self.client.lock().expect("postgres lock");
        let row = client
            .query_one("SELECT COUNT(*) FROM directory", &[])
            .map_err(store_error)?;
        Ok(row.get::<_, i64>(0) as usize)
    }

    fn snapshot(&self, item: ItemId) -> Result<Option<Snapshot>, SyncError> {
        let mut client = self.client.lock().expect("postgres lock");
        let row = client
            .query_opt(
                "SELECT upto_cursor, epoch, ct, sig, device FROM snapshots WHERE item = $1",
                &[&item.as_str()],
            )
            .map_err(store_error)?;
        row.map(|row| {
            let signature: Vec<u8> = row.get(3);
            Ok(Snapshot {
                item,
                device: row.get::<_, String>(4).parse()?,
                upto_cursor: from_i64(row.get(0))?,
                epoch: u32::try_from(row.get::<_, i64>(1))
                    .map_err(|_| SyncError::Store("negative epoch".to_string()))?,
                ciphertext: row.get(2),
                signature: signature.try_into().map_err(|_| {
                    SyncError::Store("snapshot signature has the wrong length".to_string())
                })?,
            })
        })
        .transpose()
    }

    fn snapshots(&self) -> Result<Vec<Snapshot>, SyncError> {
        let mut client = self.client.lock().expect("postgres lock");
        let rows = client
            .query(
                "SELECT item, upto_cursor, epoch, ct, sig, device FROM snapshots ORDER BY item",
                &[],
            )
            .map_err(store_error)?;
        let mut snapshots = Vec::new();
        for row in rows {
            let signature: Vec<u8> = row.get(4);
            snapshots.push(Snapshot {
                item: row.get::<_, String>(0).parse()?,
                device: row.get::<_, String>(5).parse()?,
                upto_cursor: from_i64(row.get(1))?,
                epoch: u32::try_from(row.get::<_, i64>(2))
                    .map_err(|_| SyncError::Store("negative epoch".to_string()))?,
                ciphertext: row.get(3),
                signature: signature.try_into().map_err(|_| {
                    SyncError::Store("snapshot signature has the wrong length".to_string())
                })?,
            });
        }
        Ok(snapshots)
    }

    fn ack_snapshot(
        &self,
        item: ItemId,
        device: DeviceId,
        upto_cursor: u64,
    ) -> Result<(), SyncError> {
        let mut client = self.client.lock().expect("postgres lock");
        client
            .execute(
                "INSERT INTO snapshot_acks (item, device, upto_cursor) VALUES ($1, $2, $3)
                 ON CONFLICT (item, device) DO UPDATE SET
                     upto_cursor = GREATEST(snapshot_acks.upto_cursor, EXCLUDED.upto_cursor)",
                &[&item.as_str(), &device.as_str(), &to_i64(upto_cursor)?],
            )
            .map_err(store_error)?;
        Ok(())
    }

    fn acks_for_item(&self, item: ItemId) -> Result<Vec<(DeviceId, u64)>, SyncError> {
        let mut client = self.client.lock().expect("postgres lock");
        let rows = client
            .query(
                "SELECT device, upto_cursor FROM snapshot_acks WHERE item = $1",
                &[&item.as_str()],
            )
            .map_err(store_error)?;
        let mut acks = Vec::new();
        for row in rows {
            acks.push((
                row.get::<_, String>(0).parse()?,
                from_i64(row.get::<_, i64>(1))?,
            ));
        }
        Ok(acks)
    }

    fn drop_changes_for_item_upto(&self, item: ItemId, cursor: u64) -> Result<usize, SyncError> {
        let mut client = self.client.lock().expect("postgres lock");
        let count = client
            .execute(
                "DELETE FROM changes WHERE item = $1 AND cursor <= $2",
                &[&item.as_str(), &to_i64(cursor)?],
            )
            .map_err(store_error)?;
        Ok(count as usize)
    }

    fn item_exists(&self, item: ItemId) -> Result<bool, SyncError> {
        let mut client = self.client.lock().expect("postgres lock");
        let row = client
            .query_one(
                "SELECT EXISTS(SELECT 1 FROM changes WHERE item = $1)
                    OR EXISTS(SELECT 1 FROM snapshots WHERE item = $1)",
                &[&item.as_str()],
            )
            .map_err(store_error)?;
        Ok(row.get::<_, bool>(0))
    }
    fn snapshot_headers(&self) -> Result<Vec<(ItemId, u64, u32, DeviceId, usize)>, SyncError> {
        let mut client = self.client.lock().expect("postgres lock");
        let rows = client
            .query(
                "SELECT item, upto_cursor, epoch, device, LENGTH(ct) FROM snapshots ORDER BY item",
                &[],
            )
            .map_err(store_error)?;
        let mut headers = Vec::new();
        for row in rows {
            let len: i32 = row.get(4);
            headers.push((
                row.get::<_, String>(0).parse()?,
                from_i64(row.get::<_, i64>(1))?,
                u32::try_from(row.get::<_, i64>(2))
                    .map_err(|_| SyncError::Store("negative epoch".to_string()))?,
                row.get::<_, String>(3).parse()?,
                len.max(0) as usize,
            ));
        }
        Ok(headers)
    }

    fn ack_cursor(&self, item: ItemId, device: DeviceId) -> Result<Option<u64>, SyncError> {
        let mut client = self.client.lock().expect("postgres lock");
        let row = client
            .query_opt(
                "SELECT upto_cursor FROM snapshot_acks WHERE item = $1 AND device = $2",
                &[&item.as_str(), &device.as_str()],
            )
            .map_err(store_error)?;
        row.map(|row| from_i64(row.get::<_, i64>(0))).transpose()
    }

    fn purge_expired_directory(&self, now: i64) -> Result<(), SyncError> {
        let mut client = self.client.lock().expect("postgres lock");
        client
            .execute(
                "DELETE FROM directory WHERE lease_expires_at <= $1",
                &[&now],
            )
            .map_err(store_error)?;
        Ok(())
    }

    fn directory_live_count(&self, now: i64) -> Result<usize, SyncError> {
        let mut client = self.client.lock().expect("postgres lock");
        let row = client
            .query_one(
                "SELECT COUNT(*) FROM directory WHERE lease_expires_at > $1",
                &[&now],
            )
            .map_err(store_error)?;
        Ok(row.get::<_, i64>(0).max(0) as usize)
    }

    fn directory_contains(&self, key: &[u8; 32]) -> Result<bool, SyncError> {
        let mut client = self.client.lock().expect("postgres lock");
        let row = client
            .query_opt(
                "SELECT 1 FROM directory WHERE printer_key = $1",
                &[&key.to_vec()],
            )
            .map_err(store_error)?;
        Ok(row.is_some())
    }

    fn directory_headers(&self, now: i64) -> Result<Vec<([u8; 32], usize, i64)>, SyncError> {
        let mut client = self.client.lock().expect("postgres lock");
        let rows = client
            .query(
                "SELECT printer_key, LENGTH(ct), lease_expires_at FROM directory
                 WHERE lease_expires_at > $1 ORDER BY printer_key",
                &[&now],
            )
            .map_err(store_error)?;
        let mut headers = Vec::new();
        for row in rows {
            let key: Vec<u8> = row.get(0);
            headers.push((
                key.try_into().map_err(|_| {
                    SyncError::Store("printer key has the wrong length".to_string())
                })?,
                row.get::<_, i32>(1).max(0) as usize,
                row.get::<_, i64>(2),
            ));
        }
        Ok(headers)
    }

    fn directory_entry(&self, key: &[u8; 32]) -> Result<Option<StoredDirectoryEntry>, SyncError> {
        let mut client = self.client.lock().expect("postgres lock");
        let row = client
            .query_opt(
                "SELECT ct, lease_expires_at FROM directory WHERE printer_key = $1",
                &[&key.to_vec()],
            )
            .map_err(store_error)?;
        row.map(|row| {
            Ok(StoredDirectoryEntry {
                printer_key: *key,
                ciphertext: row.get(0),
                lease_expires_at: row.get(1),
            })
        })
        .transpose()
    }

    fn store_rotation(&self, epoch: u32, wraps: &[u8], sig: &[u8]) -> Result<(), SyncError> {
        let mut client = self.client.lock().expect("postgres lock");
        let mut transaction = client.transaction().map_err(store_error)?;
        transaction
            .execute(
                "INSERT INTO meta (key, value) VALUES ('key_epoch', $1)
                 ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
                &[&epoch.to_be_bytes().to_vec()],
            )
            .map_err(store_error)?;
        transaction
            .execute(
                "INSERT INTO meta (key, value) VALUES ($1, $2)
                 ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
                &[&format!("rotation:{epoch}"), &wraps.to_vec()],
            )
            .map_err(store_error)?;
        transaction
            .execute(
                "INSERT INTO meta (key, value) VALUES ($1, $2)
                 ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value",
                &[&format!("rotation-sig:{epoch}"), &sig.to_vec()],
            )
            .map_err(store_error)?;
        transaction.commit().map_err(store_error)
    }

    fn changes_since_budget(
        &self,
        since: u64,
        max_count: usize,
        max_bytes: usize,
    ) -> Result<Vec<StoredChange>, SyncError> {
        let mut client = self.client.lock().expect("postgres lock");
        let rows = client
            .query(
                "SELECT cursor, LENGTH(ct) FROM changes WHERE cursor > $1 ORDER BY cursor LIMIT $2",
                &[&to_i64(since)?, &(max_count as i64)],
            )
            .map_err(store_error)?;
        let mut selected: Vec<u64> = Vec::new();
        let mut budget = 0usize;
        for row in rows {
            let len: i32 = row.get(1);
            let len = len.max(0) as usize;
            if !selected.is_empty() && budget + len > max_bytes {
                break;
            }
            budget += len;
            selected.push(from_i64(row.get::<_, i64>(0))?);
        }
        let mut changes = Vec::new();
        for cursor in selected {
            let row = client
                .query_one(
                    "SELECT cursor, item, seq, epoch, device, ct, sig FROM changes WHERE cursor = $1",
                    &[&to_i64(cursor)?],
                )
                .map_err(store_error)?;
            let signature: Vec<u8> = row.get(6);
            changes.push(StoredChange {
                cursor: from_i64(row.get::<_, i64>(0))?,
                item: row.get::<_, String>(1).parse()?,
                seq: from_i64(row.get::<_, i64>(2))?,
                epoch: u32::try_from(row.get::<_, i64>(3))
                    .map_err(|_| SyncError::Store("negative epoch".to_string()))?,
                device: row.get::<_, String>(4).parse()?,
                ciphertext: row.get(5),
                signature: signature.try_into().map_err(|_| {
                    SyncError::Store("change signature has the wrong length".to_string())
                })?,
            });
        }
        Ok(changes)
    }

    fn reserve_counter_block(
        &self,
        key: &[u8; 32],
        size: u32,
    ) -> Result<StoredCounterBlock, SyncError> {
        if size == 0 || size > 10_000 {
            return Err(SyncError::InvalidData(format!(
                "counter block size {size} is outside 1..=10000"
            )));
        }
        let mut client = self.client.lock().expect("postgres lock");
        let mut transaction = client.transaction().map_err(store_error)?;
        let row = transaction
            .query_one(
                "SELECT COALESCE(MAX(start + size), 0) FROM counters WHERE key = $1",
                &[&key.to_vec()],
            )
            .map_err(store_error)?;
        let start = from_i64(row.get::<_, i64>(0))?;
        transaction
            .execute(
                "INSERT INTO counters (key, start, size) VALUES ($1, $2, $3)",
                &[&key.to_vec(), &to_i64(start)?, &i64::from(size)],
            )
            .map_err(store_error)?;
        transaction.commit().map_err(store_error)?;
        Ok(StoredCounterBlock {
            key: *key,
            start,
            size,
        })
    }
}
