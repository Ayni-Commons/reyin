//! API idempotency records (`api_idempotency`).
//!
//! Semantics follow the control API: a key is scoped to a method, carries a
//! fingerprint of the request parameters, lives 24 hours from first use, and
//! is `in_progress` until the effect finishes. Only the fingerprint is stored,
//! never the parameters; the result must be identifiers only and is capped.

use rusqlite::{OptionalExtension, params};
use sha2::{Digest, Sha256};

use super::{AutomationDb, Result, StoreError, Tx};

/// How long a key lives, counted from first use.
pub const IDEMPOTENCY_TTL_SECS: i64 = 24 * 60 * 60;
/// Largest stored result, in bytes. Larger results must be replaced by ids.
pub const MAX_RESULT_BYTES: usize = 16 * 1024;
/// Most keys kept at once; further first uses fail with [`StoreError::Full`]
/// (after expired keys are dropped), so a client cannot grow the file.
pub const MAX_IDEMPOTENCY_ROWS: i64 = 10_000;

/// SHA-256 of already-canonical request bytes (sorted keys, no whitespace, no
/// idempotency key), as 64 lowercase hex characters. The dispatcher owns the
/// canonical form; the store only needs a stable digest.
pub fn fingerprint_of_canonical(canonical: &[u8]) -> String {
    super::hex(&Sha256::digest(canonical))
}

/// What [`Tx::idempotency_begin`] decided.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Begin {
    /// First use: run the method, then complete or abandon the key.
    Started,
    /// The same request finished: return this stored result, run nothing.
    Replay(String),
    /// The same request is still running (retryable).
    InProgress,
    /// The key was used with different parameters: run nothing.
    Mismatch,
}

fn check_method(method: &str) -> Result<()> {
    super::check_ident(method, 1, 64, "method")
}

fn check_key(key: &str) -> Result<()> {
    super::check_ident(key, 16, 128, "idempotency key")
}

fn check_fingerprint(fp: &str) -> Result<()> {
    if fp.len() == 64 && fp.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
        Ok(())
    } else {
        Err(StoreError::Invalid("fingerprint"))
    }
}

impl Tx<'_> {
    /// Start or look up a key. Finished keys older than 24 hours from first
    /// use are dropped first, so after expiry the key is new. A key still
    /// `in_progress` is never expired by time: a long request or a clock step
    /// forward must not let a second caller run the same key. It is freed by
    /// [`Tx::idempotency_abandon`], by completion, or by
    /// [`AutomationDb::idempotency_release_in_progress`] at daemon start.
    pub fn idempotency_begin(
        &self,
        method: &str,
        key: &str,
        fingerprint: &str,
        now: i64,
    ) -> Result<Begin> {
        check_method(method)?;
        check_key(key)?;
        check_fingerprint(fingerprint)?;
        super::check_time(now)?;
        let tx = self.sqlite();
        tx.execute(
            "DELETE FROM api_idempotency WHERE state = 'done' AND created_at <= ?1",
            params![now.saturating_sub(IDEMPOTENCY_TTL_SECS)],
        )?;
        let row: Option<(String, String, Option<String>)> = tx
            .query_row(
                "SELECT fingerprint, state, result_json FROM api_idempotency \
                 WHERE method = ?1 AND key = ?2",
                params![method, key],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        match row {
            Some((fp, _, _)) if fp != fingerprint => Ok(Begin::Mismatch),
            Some((_, state, Some(result))) if state == "done" => Ok(Begin::Replay(result)),
            Some(_) => Ok(Begin::InProgress),
            None => {
                let rows: i64 =
                    tx.query_row("SELECT count(*) FROM api_idempotency", [], |r| r.get(0))?;
                if rows >= MAX_IDEMPOTENCY_ROWS {
                    return Err(StoreError::Full);
                }
                tx.execute(
                    "INSERT INTO api_idempotency \
                     (method, key, fingerprint, state, result_json, created_at) \
                     VALUES (?1, ?2, ?3, 'in_progress', NULL, ?4)",
                    params![method, key, fingerprint, now],
                )?;
                Ok(Begin::Started)
            }
        }
    }

    /// Record the result of a started key. `result_json` must hold
    /// identifiers only and be at most [`MAX_RESULT_BYTES`]; the caller
    /// replaces a larger result by its ids. Call this in the same
    /// transaction as the effect when the effect lives in `automation.db`.
    pub fn idempotency_complete(
        &self,
        method: &str,
        key: &str,
        fingerprint: &str,
        result_json: &str,
    ) -> Result<()> {
        check_method(method)?;
        check_key(key)?;
        check_fingerprint(fingerprint)?;
        if result_json.len() > MAX_RESULT_BYTES {
            return Err(StoreError::Invalid("result larger than 16 KiB"));
        }
        let changed = self.sqlite().execute(
            "UPDATE api_idempotency SET state = 'done', result_json = ?4 \
             WHERE method = ?1 AND key = ?2 AND fingerprint = ?3 AND state = 'in_progress'",
            params![method, key, fingerprint, result_json],
        )?;
        if changed == 1 {
            Ok(())
        } else {
            Err(StoreError::NotInProgress)
        }
    }

    /// Free an in-progress key after a failure that left no effect (including
    /// a transient error), so the client can retry. Never use this to hide a
    /// finished effect.
    pub fn idempotency_abandon(&self, method: &str, key: &str, fingerprint: &str) -> Result<()> {
        check_method(method)?;
        check_key(key)?;
        check_fingerprint(fingerprint)?;
        let changed = self.sqlite().execute(
            "DELETE FROM api_idempotency \
             WHERE method = ?1 AND key = ?2 AND fingerprint = ?3 AND state = 'in_progress'",
            params![method, key, fingerprint],
        )?;
        if changed == 1 {
            Ok(())
        } else {
            Err(StoreError::NotInProgress)
        }
    }
}

impl AutomationDb {
    /// [`Tx::idempotency_begin`] in its own transaction.
    pub fn idempotency_begin(
        &self,
        method: &str,
        key: &str,
        fingerprint: &str,
        now: i64,
    ) -> Result<Begin> {
        self.transaction(|tx| tx.idempotency_begin(method, key, fingerprint, now))
    }

    /// [`Tx::idempotency_complete`] in its own transaction.
    pub fn idempotency_complete(
        &self,
        method: &str,
        key: &str,
        fingerprint: &str,
        result_json: &str,
    ) -> Result<()> {
        self.transaction(|tx| tx.idempotency_complete(method, key, fingerprint, result_json))
    }

    /// [`Tx::idempotency_abandon`] in its own transaction.
    pub fn idempotency_abandon(&self, method: &str, key: &str, fingerprint: &str) -> Result<()> {
        self.transaction(|tx| tx.idempotency_abandon(method, key, fingerprint))
    }

    /// Call once at daemon start, before serving requests: drops every
    /// `in_progress` key left by a process that died mid-request, so retries
    /// are not refused for 24 hours. This is safe because an effect inside
    /// `automation.db` is atomic with its result (so none is half-done) and
    /// `batch.start` is protected by the batch layer's own key. Returns how
    /// many keys were released.
    ///
    /// Precondition: this process is the only one using the file (one daemon
    /// per data directory; nothing here enforces it). Call it from a second
    /// process and a live request can run twice. An effect outside
    /// `automation.db` (a print, an HTTP call) is re-run after release unless
    /// its own layer deduplicates it, as the batch key does for `batch.start`.
    pub fn idempotency_release_in_progress(&self) -> Result<usize> {
        self.transaction(|tx| {
            Ok(tx.sqlite().execute(
                "DELETE FROM api_idempotency WHERE state = 'in_progress'",
                [],
            )?)
        })
    }

    /// Drop expired finished keys and truncate the write-ahead log so the deleted
    /// results leave the file. Returns the number of keys dropped.
    pub fn idempotency_purge_expired(&self, now: i64) -> Result<usize> {
        let n = self.transaction(|tx| {
            Ok(tx.sqlite().execute(
                "DELETE FROM api_idempotency WHERE state = 'done' AND created_at <= ?1",
                params![now.saturating_sub(IDEMPOTENCY_TTL_SECS)],
            )?)
        })?;
        self.checkpoint()?;
        Ok(n)
    }
}
