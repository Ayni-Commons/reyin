//! One-time removal of value-derived bytes that builds before CORE-S1 (finding
//! CUR-03) left in the journal file.
//!
//! Those builds stored the SHA-256 of the resolved label document in
//! `jobs.source_sha256` for jobs with secret values, and did not use
//! `secure_delete`. Rewriting the live rows is not enough: copies of the digest
//! stay in freed pages, free blocks of live pages and WAL frames of rows that
//! were rewritten or pruned. So the step rewrites the live rows and then always
//! runs `VACUUM` (which rebuilds the file from live content only) and a
//! truncating WAL checkpoint, and records that it has run in `journal_scrubs`.
//!
//! Cost: `VACUUM` rewrites the whole database once and needs free disk space of
//! about the journal's size plus its WAL; at the retention the journal keeps
//! (finished jobs are pruned) that is a fraction of a second for typical
//! journals and seconds for a very large one. It runs once per journal, on the
//! first open with this build, while no other connection exists. `VACUUM` keeps
//! the relative `rowid` order the FIFO queue relies on. The step touches no
//! `schema_migrations` row and no schema object a downgrade guard looks at.
//! The marker is written only after the checkpoint reported success, so an
//! interrupted or busy run is repeated on the next open.
//!
//! Limit: a build older than this one that opens the journal again writes
//! digests for new secret jobs again (the schema version is unchanged); run
//! this build on the data directory to scrub them. Copies in deleted files,
//! backups and file-system snapshots are outside what the product can scrub.

use reyin_model::Error;
use rusqlite::Connection;

use super::SECRET_JOB_SOURCE_MARKER;

/// Name of this step in `journal_scrubs`.
const STEP: &str = "secret-job-digests-v1";

/// Run the step if this journal has not had it yet.
pub(crate) fn run_once(conn: &Connection) -> Result<(), Error> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS journal_scrubs (
           name TEXT PRIMARY KEY,
           applied_at INTEGER NOT NULL
         );",
    )
    .map_err(crate::error::from_sqlite)?;
    let done: bool = conn
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM journal_scrubs WHERE name = ?1)",
            [STEP],
            |r| r.get(0),
        )
        .map_err(crate::error::from_sqlite)?;
    if done {
        return Ok(());
    }
    rewrite_rows(conn)?;
    // `VACUUM` cannot run inside a transaction; there is none here.
    conn.execute_batch("VACUUM;")
        .map_err(crate::error::from_sqlite)?;
    if !truncate_wal(conn)? {
        // Another connection holds the database, so old frames may remain:
        // leave the marker unset and try again at the next open. No value is
        // logged.
        tracing::warn!("journal scrub: the WAL could not be truncated; it will be retried");
        return Ok(());
    }
    conn.execute(
        "INSERT INTO journal_scrubs (name, applied_at) VALUES (?1, ?2)",
        rusqlite::params![STEP, time::OffsetDateTime::now_utc().unix_timestamp()],
    )
    .map_err(crate::error::from_sqlite)?;
    Ok(())
}

/// Replace the digest in the live rows of secret jobs and secret batches.
fn rewrite_rows(conn: &Connection) -> Result<(), Error> {
    conn.execute(
        "UPDATE jobs SET source_sha256 = ?1 WHERE contains_secrets = 1 AND source_sha256 != ?1",
        [SECRET_JOB_SOURCE_MARKER],
    )
    .map_err(crate::error::from_sqlite)?;
    conn.execute(
        "UPDATE batches SET source_sha256 = NULL \
         WHERE contains_secrets = 1 AND source_sha256 IS NOT NULL",
        [],
    )
    .map_err(crate::error::from_sqlite)?;
    Ok(())
}

/// `wal_checkpoint(TRUNCATE)`; `true` when nothing was busy and every frame
/// reached the main file.
fn truncate_wal(conn: &Connection) -> Result<bool, Error> {
    let (busy, log, checkpointed): (i64, i64, i64) = conn
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .map_err(crate::error::from_sqlite)?;
    Ok(busy == 0 && (log <= 0 || checkpointed == log))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const DIGEST: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";

    fn file_has_digest(path: &std::path::Path) -> usize {
        let mut count = 0;
        for name in ["journal.sqlite", "journal.sqlite-wal"] {
            let bytes = std::fs::read(path.join(name)).unwrap_or_default();
            count += bytes
                .windows(DIGEST.len())
                .filter(|w| *w == DIGEST.as_bytes())
                .count();
        }
        count
    }

    /// A journal as an older build left it: many secret jobs whose digest was
    /// rewritten on every state change and then pruned, written without
    /// `secure_delete`, so copies stay in freed space and in the WAL.
    fn old_journal(dir: &std::path::Path, keep_secret_rows: bool) -> Connection {
        let conn = Connection::open(dir.join("journal.sqlite")).unwrap();
        conn.pragma_update(None, "journal_mode", "WAL").unwrap();
        conn.pragma_update(None, "secure_delete", false).unwrap();
        super::super::schema::migrate(&conn).unwrap();
        conn.execute_batch(
            "INSERT INTO printers(id,name,profile_id,address,transport,created_at) \
             VALUES('p','P','generic-zpl-203','{}','sim',1)",
        )
        .unwrap();
        for i in 0..60 {
            conn.execute(
                "INSERT INTO jobs(id,printer_id,state,title,origin,format,options_json,\
                 source_sha256,contains_secrets,render_time,created_at,updated_at,writer_schema) \
                 VALUES(?1,'p','pending','job','{}','\"png\"','{}',?2,1,1,1,1,4)",
                rusqlite::params![format!("job-{i:03}"), DIGEST],
            )
            .unwrap();
        }
        // State changes rewrite the row (as `update_job` did) ...
        conn.execute("UPDATE jobs SET state = 'processing', updated_at = 2", [])
            .unwrap();
        conn.execute("UPDATE jobs SET state = 'completed', updated_at = 3", [])
            .unwrap();
        // ... and pruning deletes finished rows.
        if !keep_secret_rows {
            conn.execute("DELETE FROM jobs", []).unwrap();
        } else {
            conn.execute("DELETE FROM jobs WHERE id < 'job-040'", [])
                .unwrap();
        }
        conn
    }

    #[test]
    fn row_rewrite_alone_leaves_deleted_copies_and_the_full_step_removes_them() {
        for keep in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let conn = old_journal(dir.path(), keep);
            let planted = file_has_digest(dir.path());
            assert!(planted > 0, "the old journal holds digests (keep={keep})");

            // The first version of the scrub: rewrite live rows and checkpoint
            // with `secure_delete` on. Deleted rows keep their copies.
            conn.pragma_update(None, "secure_delete", true).unwrap();
            rewrite_rows(&conn).unwrap();
            assert!(truncate_wal(&conn).unwrap());
            assert!(
                file_has_digest(dir.path()) > 0,
                "without VACUUM old copies survive (keep={keep})"
            );

            // The one-time step removes them all, also when no secret row is
            // left to rewrite.
            run_once(&conn).unwrap();
            assert_eq!(file_has_digest(dir.path()), 0, "keep={keep}");
            let marked: i64 = conn
                .query_row("SELECT COUNT(*) FROM journal_scrubs", [], |r| r.get(0))
                .unwrap();
            assert_eq!(marked, 1);
            let live: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM jobs WHERE source_sha256 != 'redacted'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(live, 0);
        }
    }

    #[test]
    fn step_runs_once_and_keeps_queue_order() {
        let dir = tempfile::tempdir().unwrap();
        let conn = old_journal(dir.path(), true);
        let order = |c: &Connection| -> Vec<String> {
            c.prepare("SELECT id FROM jobs ORDER BY rowid")
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .map(Result::unwrap)
                .collect()
        };
        let before = order(&conn);
        run_once(&conn).unwrap();
        assert_eq!(order(&conn), before, "VACUUM keeps the rowid order");
        let applied: i64 = conn
            .query_row("SELECT applied_at FROM journal_scrubs", [], |r| r.get(0))
            .unwrap();
        // A second open does not repeat the step: a planted digest stays.
        conn.execute("UPDATE jobs SET source_sha256 = ?1", [DIGEST])
            .unwrap();
        run_once(&conn).unwrap();
        let again: i64 = conn
            .query_row("SELECT applied_at FROM journal_scrubs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(applied, again);
        let planted: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM jobs WHERE source_sha256 = ?1",
                [DIGEST],
                |r| r.get(0),
            )
            .unwrap();
        assert!(planted > 0, "the step is recorded as done and not repeated");
    }

    #[test]
    fn secret_batch_digest_is_cleared() {
        let dir = tempfile::tempdir().unwrap();
        let conn = old_journal(dir.path(), false);
        for (id, secret) in [("b1", 1), ("b2", 0)] {
            conn.execute(
                "INSERT INTO batches(id,title,printer_id,state,chunk_size,copies,render_time,\
                 options_json,template_sha256,row_total,label_total,source_sha256,resumable,\
                 contains_secrets,created_at,updated_at) \
                 VALUES(?1,'t','p','running',10,1,1,'{}',?3,1,1,?3,0,?2,1,1)",
                rusqlite::params![id, secret, DIGEST],
            )
            .unwrap();
        }
        run_once(&conn).unwrap();
        let sources: Vec<Option<String>> = conn
            .prepare("SELECT source_sha256 FROM batches ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(sources, [None, Some(DIGEST.to_string())]);
    }

    #[test]
    fn step_leaves_the_schema_version_and_guard_alone() {
        let dir = tempfile::tempdir().unwrap();
        let conn = old_journal(dir.path(), false);
        let version = |c: &Connection| -> i32 {
            c.query_row("SELECT MAX(version) FROM schema_migrations", [], |r| {
                r.get(0)
            })
            .unwrap()
        };
        let before = version(&conn);
        run_once(&conn).unwrap();
        assert_eq!(version(&conn), before);
        let guard: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'jobs_v4_writer_guard'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(guard, 1);
        super::super::schema::refuse_newer(&conn).unwrap();
    }
}
