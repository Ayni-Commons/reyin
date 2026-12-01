//! The audit log (`audit_log`): append-only and hash-chained.
//!
//! Each row holds a time, the method, the caller identity, a target id and a
//! short outcome, and the SHA-256 chain links it to the row before. Every
//! text field comes from a restricted alphabet (no spaces, slashes, `?`, `=`
//! or quotes), so a path, query string, body or free text cannot be written
//! by accident. The chain detects an edited, reordered, removed or truncated
//! row. Retention is guarded in the database (see `v1.sql`): the checkpoint
//! only moves forward, must carry the hash of the row it names, and may pass
//! only rows at least a day older than the newest row, or beyond the row cap.
//! Pruning by the row cap on append does not checkpoint the write-ahead log;
//! [`AutomationDb::audit_prune`] does. Honest limit: it is unkeyed, so a writer who rewrites the whole chain
//! and the retention checkpoint cannot be detected.

use rusqlite::{OptionalExtension, params};
use sha2::{Digest, Sha256};

use super::{AutomationDb, Result, StoreError, Tx};

/// Rows kept at most; older rows are pruned on append.
pub const MAX_AUDIT_ROWS: i64 = 100_000;
/// Default age after which rows are pruned by [`AutomationDb::audit_prune`].
pub const AUDIT_RETENTION_SECS: i64 = 365 * 24 * 60 * 60;
/// Shortest retention the store accepts. The database also enforces it: rows
/// can leave only when they are at least this much older than the newest row
/// (or the row cap is exceeded), and the newest row never leaves by age.
pub const MIN_AUDIT_RETENTION_SECS: i64 = 24 * 60 * 60;
/// Most rows one [`Tx::audit_list`] call returns.
pub const MAX_AUDIT_LIST: usize = 1000;

/// What to record. Identifiers and outcomes only, never parameters.
#[derive(Debug, Clone, Copy)]
pub struct AuditEntry<'a> {
    /// Unix seconds.
    pub at: i64,
    /// Method name, 1 to 64 of `[A-Za-z0-9._:-]`.
    pub method: &'a str,
    /// Caller identity (for example `control`), 1 to 64 of the same set.
    pub actor: &'a str,
    /// Target id, 0 to 128 of the same set.
    pub target: &'a str,
    /// Outcome code (for example `ok` or `error:-32011`), 1 to 64 of the same set.
    pub result: &'a str,
}

/// A stored audit row.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct AuditRecord {
    /// Sequence number, 1 upward, never reused.
    pub seq: i64,
    /// Unix seconds.
    pub at: i64,
    /// Method name.
    pub method: String,
    /// Caller identity.
    pub actor: String,
    /// Target id.
    pub target: String,
    /// Outcome code.
    pub result: String,
}

fn chain_hash(prev: &[u8; 32], seq: i64, e: &AuditEntry<'_>) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"reyin.audit.v1\0");
    h.update(prev);
    h.update(seq.to_be_bytes());
    h.update(e.at.to_be_bytes());
    for field in [e.method, e.actor, e.target, e.result] {
        h.update(u32::try_from(field.len()).unwrap_or(u32::MAX).to_be_bytes());
        h.update(field.as_bytes());
    }
    h.finalize().into()
}

fn blob32(v: Vec<u8>) -> Result<[u8; 32]> {
    v.try_into().map_err(|_| StoreError::Sqlite("corrupt"))
}

fn last_seq(tx: &rusqlite::Transaction<'_>) -> Result<i64> {
    Ok(tx
        .query_row(
            "SELECT seq FROM sqlite_sequence WHERE name = 'audit_log'",
            [],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(0))
}

fn meta(tx: &rusqlite::Transaction<'_>) -> Result<(i64, Vec<u8>)> {
    Ok(tx.query_row(
        "SELECT pruned_through, pruned_hash FROM audit_meta WHERE id = 1",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?)
}

impl Tx<'_> {
    /// Append one row and return its sequence number. This store never drops
    /// a row silently; the caller decides whether a failure to audit fails
    /// the mutation.
    pub fn audit_append(&self, e: &AuditEntry<'_>) -> Result<i64> {
        super::check_time(e.at)?;
        super::check_ident(e.method, 1, 64, "audit method")?;
        super::check_ident(e.actor, 1, 64, "audit actor")?;
        super::check_ident(e.target, 0, 128, "audit target")?;
        super::check_ident(e.result, 1, 64, "audit result")?;
        let tx = self.sqlite();
        let last = last_seq(tx)?;
        let (pruned_through, pruned_hash) = meta(tx)?;
        let prev = match tx
            .query_row(
                "SELECT hash FROM audit_log WHERE seq = ?1",
                params![last],
                |r| r.get::<_, Vec<u8>>(0),
            )
            .optional()?
        {
            Some(h) => blob32(h)?,
            None if last == pruned_through => blob32(pruned_hash)?,
            // The newest rows are gone: refuse to extend a broken chain.
            None => return Err(StoreError::AuditChainBroken(last)),
        };
        let seq = last + 1;
        let hash = chain_hash(&prev, seq, e);
        tx.execute(
            "INSERT INTO audit_log (seq, at, method, actor, target, result, prev_hash, hash) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                seq,
                e.at,
                e.method,
                e.actor,
                e.target,
                e.result,
                &prev[..],
                &hash[..]
            ],
        )?;
        if seq - pruned_through > MAX_AUDIT_ROWS {
            self.audit_prune_through(seq - MAX_AUDIT_ROWS)?;
        }
        Ok(seq)
    }

    /// Rows with `seq > after`, oldest first, at most `limit`
    /// (capped at [`MAX_AUDIT_LIST`]).
    pub fn audit_list(&self, after: i64, limit: usize) -> Result<Vec<AuditRecord>> {
        let limit = i64::try_from(limit.min(MAX_AUDIT_LIST)).unwrap_or(0);
        let mut stmt = self.sqlite().prepare(
            "SELECT seq, at, method, actor, target, result FROM audit_log \
             WHERE seq > ?1 ORDER BY seq LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![after, limit], |r| {
            Ok(AuditRecord {
                seq: r.get(0)?,
                at: r.get(1)?,
                method: r.get(2)?,
                actor: r.get(3)?,
                target: r.get(4)?,
                result: r.get(5)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// Check the whole chain and return the number of rows verified. Detects
    /// an edited, reordered, removed or truncated-from-the-end row.
    pub fn audit_verify(&self) -> Result<i64> {
        let tx = self.sqlite();
        let (pruned_through, pruned_hash) = meta(tx)?;
        let mut prev = blob32(pruned_hash)?;
        let mut expected = pruned_through + 1;
        let mut stmt = tx.prepare(
            "SELECT seq, at, method, actor, target, result, prev_hash, hash \
             FROM audit_log ORDER BY seq",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let seq: i64 = r.get(0)?;
            let method: String = r.get(2)?;
            let actor: String = r.get(3)?;
            let target: String = r.get(4)?;
            let result: String = r.get(5)?;
            let entry = AuditEntry {
                at: r.get(1)?,
                method: &method,
                actor: &actor,
                target: &target,
                result: &result,
            };
            let (Ok(stored_prev), Ok(stored_hash)) = (blob32(r.get(6)?), blob32(r.get(7)?)) else {
                return Err(StoreError::AuditChainBroken(expected));
            };
            if seq != expected
                || stored_prev != prev
                || chain_hash(&prev, seq, &entry) != stored_hash
            {
                return Err(StoreError::AuditChainBroken(expected));
            }
            prev = stored_hash;
            expected += 1;
        }
        drop(rows);
        drop(stmt);
        if last_seq(tx)? != expected - 1 {
            return Err(StoreError::AuditChainBroken(expected));
        }
        Ok(expected - 1 - pruned_through)
    }

    /// Move the retention checkpoint to `through` and delete rows up to it.
    fn audit_prune_through(&self, through: i64) -> Result<i64> {
        let tx = self.sqlite();
        let (pruned_through, _) = meta(tx)?;
        if through <= pruned_through {
            return Ok(0);
        }
        let hash: Vec<u8> = tx
            .query_row(
                "SELECT hash FROM audit_log WHERE seq = ?1",
                params![through],
                |r| r.get(0),
            )
            .map_err(|_| StoreError::AuditChainBroken(through))?;
        tx.execute(
            "UPDATE audit_meta SET pruned_through = ?1, pruned_hash = ?2 WHERE id = 1",
            params![through, hash],
        )?;
        let n = tx.execute("DELETE FROM audit_log WHERE seq <= ?1", params![through])?;
        Ok(n as i64)
    }
}

impl AutomationDb {
    /// [`Tx::audit_append`] in its own transaction.
    pub fn audit_append(&self, e: &AuditEntry<'_>) -> Result<i64> {
        self.transaction(|tx| tx.audit_append(e))
    }

    /// [`Tx::audit_list`] in its own transaction.
    pub fn audit_list(&self, after: i64, limit: usize) -> Result<Vec<AuditRecord>> {
        self.read(|tx| tx.audit_list(after, limit))
    }

    /// [`Tx::audit_verify`] in its own transaction.
    pub fn audit_verify(&self) -> Result<i64> {
        self.read(|tx| tx.audit_verify())
    }

    /// Delete the leading run of rows older than `retention_secs` (use
    /// [`AUDIT_RETENTION_SECS`]), keeping the chain verifiable through a
    /// checkpoint, then truncate the write-ahead log. Only a leading run is
    /// removed, so a clock that moved backwards cannot punch a hole. Returns
    /// the rows deleted.
    pub fn audit_prune(&self, now: i64, retention_secs: i64) -> Result<i64> {
        super::check_time(now)?;
        if retention_secs < MIN_AUDIT_RETENTION_SECS {
            return Err(StoreError::Invalid("retention below one day"));
        }
        let cutoff = now.saturating_sub(retention_secs);
        let n = self.transaction(|tx| {
            let through: Option<i64> = tx.sqlite().query_row(
                "SELECT COALESCE(MIN(seq) - 1, (SELECT MAX(seq) FROM audit_log)) \
                 FROM audit_log WHERE at >= ?1",
                params![cutoff],
                |r| r.get(0),
            )?;
            let newest: i64 =
                tx.sqlite()
                    .query_row("SELECT COALESCE(MAX(seq), 0) FROM audit_log", [], |r| {
                        r.get(0)
                    })?;
            match through.map(|t| t.min(newest - 1)) {
                Some(t) if t > 0 => tx.audit_prune_through(t),
                _ => Ok(0),
            }
        })?;
        self.checkpoint()?;
        Ok(n)
    }
}
