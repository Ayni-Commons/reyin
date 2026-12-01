//! The journal schema and forward-only migrations.
//!
//! Version 1 is the initial engine schema. Version 2 adds the recovery
//! columns (`pause_reason`, `error_code`, `expires_at`), the
//! `jobs_by_printer_state` index and the `printers.needs_setup` flag, which
//! were not part of the first journal. Version 3 adds local label-counter
//! allocation state. Version 4 adds the batch tables, the batch origin and
//! queue-order columns of `jobs` and a guard that makes older binaries stop
//! writing jobs (see [`v4`]). Migrations run in a single transaction and are
//! recorded in `schema_migrations`.
//!
//! A journal written by a **newer** schema than [`SCHEMA_VERSION`] is refused
//! with `E_JOURNAL` rather than opened: migrations are forward-only and no
//! version has a down path.

use reyin_model::Error;
use rusqlite::Connection;

/// The newest schema version.
pub(crate) const SCHEMA_VERSION: i32 = 4;

fn newer_error(current: i32) -> Error {
    crate::error::journal(format!(
        "the journal has schema version {current}, newer than the version {SCHEMA_VERSION} \
         this build understands; it was written by a newer reyin. Downgrading is not \
         supported: run the newer reyin or restore a backup"
    ))
}

/// Refuse a journal written by a newer schema, **before** this build changes
/// anything (journal mode, tables): a read of `schema_migrations` only.
pub(crate) fn refuse_newer(conn: &Connection) -> Result<(), Error> {
    let table: Option<String> = rusqlite::OptionalExtension::optional(conn.query_row(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'schema_migrations'",
        [],
        |r| r.get(0),
    ))
    .map_err(crate::error::from_sqlite)?;
    if table.is_none() {
        return Ok(());
    }
    let current: i32 = conn
        .query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |r| r.get(0),
        )
        .map_err(crate::error::from_sqlite)?;
    if current > SCHEMA_VERSION {
        return Err(newer_error(current));
    }
    Ok(())
}

/// Migrate `conn` to [`SCHEMA_VERSION`].
pub(crate) fn migrate(conn: &Connection) -> Result<(), Error> {
    migrate_to(conn, SCHEMA_VERSION)
}

/// Migrate `conn` to `target` (tests use this to build old schema versions).
pub(crate) fn migrate_to(conn: &Connection, target: i32) -> Result<(), Error> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
           version INTEGER PRIMARY KEY,
           applied_at INTEGER NOT NULL
         );",
    )
    .map_err(crate::error::from_sqlite)?;
    let current: i32 = conn
        .query_row(
            "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
            [],
            |r| r.get(0),
        )
        .map_err(crate::error::from_sqlite)?;
    if current > SCHEMA_VERSION {
        return Err(newer_error(current));
    }
    if current >= target {
        return Ok(());
    }
    let tx = conn
        .unchecked_transaction()
        .map_err(crate::error::from_sqlite)?;
    for version in (current + 1)..=target {
        match version {
            1 => v1(&tx),
            2 => v2(&tx),
            3 => v3(&tx),
            4 => v4(&tx),
            other => return Err(crate::error::internal(format!("unknown migration {other}"))),
        }?;
        tx.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
            rusqlite::params![version, time::OffsetDateTime::now_utc().unix_timestamp()],
        )
        .map_err(crate::error::from_sqlite)?;
    }
    tx.commit().map_err(crate::error::from_sqlite)?;
    Ok(())
}

fn v1(tx: &rusqlite::Transaction) -> Result<(), Error> {
    tx.execute_batch(
        "CREATE TABLE printers (
           id TEXT PRIMARY KEY,
           name TEXT NOT NULL,
           profile_id TEXT NOT NULL,
           address TEXT NOT NULL,
           transport TEXT NOT NULL,
           serial TEXT,
           settings_json TEXT NOT NULL DEFAULT '{}',
           resume_policy_json TEXT NOT NULL DEFAULT '{}',
           created_at INTEGER NOT NULL,
           last_seen_at INTEGER
         );
         CREATE TABLE media_assignments (
           printer_id TEXT NOT NULL REFERENCES printers(id) ON DELETE CASCADE,
           roll TEXT NOT NULL,
           media_json TEXT NOT NULL,
           PRIMARY KEY (printer_id, roll)
         );
         CREATE TABLE jobs (
           id TEXT PRIMARY KEY,
           printer_id TEXT NOT NULL REFERENCES printers(id),
           state TEXT NOT NULL,
           title TEXT NOT NULL,
           origin TEXT NOT NULL,
           requesting_user TEXT,
           ipp_job_id INTEGER,
           format TEXT NOT NULL,
           options_json TEXT NOT NULL,
           source_sha256 TEXT NOT NULL,
           spool_document TEXT,
           spool_raster TEXT,
           render_time INTEGER NOT NULL,
           labels_total INTEGER,
           labels_sent INTEGER NOT NULL DEFAULT 0,
           labels_confirmed INTEGER NOT NULL DEFAULT 0,
           contains_secrets INTEGER NOT NULL DEFAULT 0,
           reprint_safe INTEGER NOT NULL DEFAULT 0,
           created_at INTEGER NOT NULL,
           updated_at INTEGER NOT NULL
         );
         CREATE TABLE job_events (
           id INTEGER PRIMARY KEY AUTOINCREMENT,
           job_id TEXT NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
           at INTEGER NOT NULL,
           kind TEXT NOT NULL,
           detail_json TEXT NOT NULL DEFAULT '{}'
         );",
    )
    .map_err(crate::error::from_sqlite)
}

fn v2(tx: &rusqlite::Transaction) -> Result<(), Error> {
    tx.execute_batch(
        "ALTER TABLE jobs ADD COLUMN pause_reason TEXT;
         ALTER TABLE jobs ADD COLUMN error_code TEXT;
         ALTER TABLE jobs ADD COLUMN expires_at INTEGER;
         CREATE INDEX jobs_by_printer_state ON jobs(printer_id, state);
         ALTER TABLE printers ADD COLUMN needs_setup INTEGER NOT NULL DEFAULT 0;",
    )
    .map_err(crate::error::from_sqlite)
}

fn v3(tx: &rusqlite::Transaction) -> Result<(), Error> {
    tx.execute_batch(
        "CREATE TABLE label_counters (template_id TEXT PRIMARY KEY, next_json TEXT NOT NULL);",
    )
    .map_err(crate::error::from_sqlite)
}

/// Version 4: batch printing (batch spec C2, deltas CORE-1, CORE-P1).
///
/// One forward-only transaction with these parts:
/// * `jobs.origin_batch` and `jobs.origin_chunk` (derived from the `origin`
///   JSON in the same insert, the JSON stays the source) and their index;
/// * `jobs.queue_seq`, `batches.queue_seq`, `batches.kind`,
///   `batch_rows.member` and `batch_rows.group_no` (label packs and queue);
/// * the `batches` and `batch_rows` tables;
/// * the downgrade guard: `jobs.writer_schema` and a trigger that aborts
///   inserts that do not state schema version 4. A binary older than this
///   migration does not check the schema version when it opens a journal, and
///   it names the columns of `INSERT INTO jobs`, so every one of its inserts
///   leaves the default `0` and fails at the first submit instead of writing
///   job rows that miss their batch origin. It cannot be made to refuse at
///   open: that binary is already shipped.
fn v4(tx: &rusqlite::Transaction) -> Result<(), Error> {
    tx.execute_batch(
        "ALTER TABLE jobs ADD COLUMN origin_batch TEXT;
         ALTER TABLE jobs ADD COLUMN origin_chunk INTEGER;
         ALTER TABLE jobs ADD COLUMN queue_seq INTEGER;
         ALTER TABLE jobs ADD COLUMN writer_schema INTEGER NOT NULL DEFAULT 0;
         CREATE INDEX jobs_by_batch ON jobs(origin_batch, origin_chunk);
         CREATE INDEX jobs_by_queue_seq ON jobs(queue_seq) WHERE queue_seq IS NOT NULL;
         CREATE TRIGGER jobs_v4_writer_guard BEFORE INSERT ON jobs
           WHEN NEW.writer_schema < 4
           BEGIN
             SELECT RAISE(ABORT, 'journal schema v4: this reyin build is too old to write jobs');
           END;
         CREATE TABLE batches (
           id TEXT PRIMARY KEY,
           title TEXT NOT NULL,
           kind TEXT NOT NULL DEFAULT 'batch',
           template_id TEXT,
           printer_id TEXT NOT NULL REFERENCES printers(id),
           state TEXT NOT NULL,
           pause_reason TEXT,
           chunk_size INTEGER NOT NULL,
           copies INTEGER NOT NULL,
           render_time INTEGER NOT NULL,
           options_json TEXT NOT NULL,
           template_sha256 TEXT NOT NULL,
           idempotency_key TEXT,
           row_total INTEGER NOT NULL,
           label_total INTEGER NOT NULL,
           source_sha256 TEXT,
           mapping_sha256 TEXT,
           records_sha256 TEXT,
           resumable INTEGER NOT NULL CHECK (resumable IN (0, 1)),
           contains_secrets INTEGER NOT NULL CHECK (contains_secrets IN (0, 1)),
           queue_seq INTEGER,
           last_chunk INTEGER NOT NULL DEFAULT 0,
           error_code TEXT,
           created_at INTEGER NOT NULL,
           updated_at INTEGER NOT NULL
         );
         CREATE TABLE batch_rows (
           batch_id TEXT NOT NULL REFERENCES batches(id) ON DELETE CASCADE,
           row_index INTEGER NOT NULL CHECK (row_index >= 1),
           chunk_no INTEGER,
           state TEXT NOT NULL,
           job_id TEXT REFERENCES jobs(id) ON DELETE SET NULL,
           error_code TEXT,
           skip_reason TEXT,
           source_line INTEGER,
           issue_kind TEXT,
           attempts INTEGER NOT NULL DEFAULT 0 CHECK (attempts >= 0),
           member INTEGER,
           group_no INTEGER,
           PRIMARY KEY (batch_id, row_index)
         );
         CREATE INDEX batch_rows_by_state ON batch_rows(batch_id, state);
         CREATE INDEX batch_rows_by_chunk ON batch_rows(batch_id, chunk_no);
         CREATE UNIQUE INDEX batches_idempotency ON batches(idempotency_key)
           WHERE idempotency_key IS NOT NULL;",
    )
    .map_err(crate::error::from_sqlite)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn fresh_database_migrates_to_latest() {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        let version: i32 = conn
            .query_row("SELECT MAX(version) FROM schema_migrations", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
    }

    #[test]
    fn v1_database_upgrades_and_keeps_rows() {
        let conn = Connection::open_in_memory().unwrap();
        migrate_to(&conn, 1).unwrap();
        conn.execute_batch(
            "INSERT INTO printers (id, name, profile_id, address, transport, created_at)
             VALUES ('p1', 'P', 'generic-zpl-203', '{\"kind\":\"sim\",\"address\":\"a\"}', 'sim', 1);
             INSERT INTO jobs (id, printer_id, state, title, origin, format, options_json,
                               source_sha256, render_time, created_at, updated_at)
             VALUES ('j1', 'p1', 'processing', 't', '{\"kind\":\"api\"}', '\"raw\"',
                     '{}', 'deadbeef', 1, 1, 1);",
        )
        .unwrap();
        // Upgrade: the recovery columns appear, old rows survive with defaults.
        migrate_to(&conn, SCHEMA_VERSION).unwrap();
        let columns: Vec<String> = conn
            .prepare("SELECT name FROM pragma_table_info('jobs')")
            .unwrap()
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        for col in ["pause_reason", "error_code", "expires_at"] {
            assert!(columns.iter().any(|c| c == col), "jobs must gain {col}");
        }
        let (state, pause): (String, Option<String>) = conn
            .query_row(
                "SELECT state, pause_reason FROM jobs WHERE id = 'j1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(state, "processing");
        assert_eq!(pause, None);
        // Re-running is a no-op.
        migrate(&conn).unwrap();
    }
    const PRINTER: &str =
        "INSERT INTO printers (id, name, profile_id, address, transport, created_at)
         VALUES ('p1', 'P', 'generic-zpl-203', '{\"kind\":\"sim\",\"address\":\"a\"}', 'sim', 1)";

    fn columns(conn: &Connection, table: &str) -> Vec<String> {
        conn.prepare(&format!("SELECT name FROM pragma_table_info('{table}')"))
            .unwrap()
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    }

    fn batch_insert(conn: &Connection, id: &str, key: Option<&str>) -> rusqlite::Result<usize> {
        conn.execute(
            "INSERT INTO batches (id, title, printer_id, state, chunk_size, copies, render_time,
                                  options_json, template_sha256, idempotency_key, row_total,
                                  label_total, resumable, contains_secrets, created_at, updated_at)
             VALUES (?1, 't', 'p1', 'running', 500, 1, 1, '{}', 'h', ?2, 1, 1, 1, 0, 1, 1)",
            rusqlite::params![id, key],
        )
    }

    #[test]
    fn v3_to_v4_migrates() {
        let conn = Connection::open_in_memory().unwrap();
        migrate_to(&conn, 3).unwrap();
        conn.execute_batch(PRINTER).unwrap();
        conn.execute_batch(
            "INSERT INTO jobs (id, printer_id, state, title, origin, format, options_json,
                               source_sha256, render_time, created_at, updated_at)
             VALUES ('j1', 'p1', 'completed', 't', '{\"kind\":\"api\"}', '\"raw\"',
                     '{}', 'deadbeef', 1, 1, 1);
             INSERT INTO label_counters VALUES ('tpl', '{\"serials\":7}');",
        )
        .unwrap();
        migrate(&conn).unwrap();

        let version: i32 = conn
            .query_row("SELECT MAX(version) FROM schema_migrations", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(version, 4);
        let applied: i64 = conn
            .query_row("SELECT COUNT(*) FROM schema_migrations", [], |r| r.get(0))
            .unwrap();
        assert_eq!(applied, 4, "v1..v4 recorded once each");
        let jobs = columns(&conn, "jobs");
        for col in ["origin_batch", "origin_chunk", "queue_seq", "writer_schema"] {
            assert!(jobs.iter().any(|c| c == col), "jobs must gain {col}");
        }
        for table in ["batches", "batch_rows"] {
            assert!(!columns(&conn, table).is_empty(), "{table} must exist");
        }
        // Old rows survive untouched and carry no batch origin.
        let (state, batch, chunk): (String, Option<String>, Option<i64>) = conn
            .query_row(
                "SELECT state, origin_batch, origin_chunk FROM jobs WHERE id = 'j1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!((state.as_str(), batch, chunk), ("completed", None, None));
        let counter: String = conn
            .query_row("SELECT next_json FROM label_counters", [], |r| r.get(0))
            .unwrap();
        assert_eq!(counter, "{\"serials\":7}");
        // Re-running is a no-op.
        migrate(&conn).unwrap();
        let again: i64 = conn
            .query_row("SELECT COUNT(*) FROM schema_migrations", [], |r| r.get(0))
            .unwrap();
        assert_eq!(again, 4);
    }

    #[test]
    fn failed_v4_migration_rolls_back_completely() {
        let conn = Connection::open_in_memory().unwrap();
        migrate_to(&conn, 3).unwrap();
        // A table of the same name makes the last statements of v4 fail.
        conn.execute_batch("CREATE TABLE batch_rows (x INTEGER);")
            .unwrap();
        assert!(migrate(&conn).is_err());
        let version: i32 = conn
            .query_row("SELECT MAX(version) FROM schema_migrations", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(version, 3, "the failed step is not recorded");
        let jobs = columns(&conn, "jobs");
        assert!(
            !jobs.iter().any(|c| c == "origin_batch"),
            "the ALTER TABLE statements rolled back with the failed transaction"
        );
        assert!(columns(&conn, "batches").is_empty());
    }

    #[test]
    fn v4_unknown_future_rejected() {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        conn.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, 1)",
            [SCHEMA_VERSION + 1],
        )
        .unwrap();
        let err = migrate(&conn).expect_err("a newer journal must be refused");
        assert_eq!(err.code, reyin_model::ErrorCode::EJournal);
        assert!(err.message.contains("newer"), "{}", err.message);
        // The refusal does not depend on the requested target.
        assert!(migrate_to(&conn, SCHEMA_VERSION).is_err());
    }

    /// A binary built before v4 opens a v4 journal without complaint (it only
    /// checks `version >= 3`), so refusal is structural: its `INSERT INTO jobs`
    /// names the old columns and trips the guard. This models that binary with
    /// the exact v3 statement shape.
    #[test]
    fn v4_refused_by_older_binary() {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        conn.execute_batch(PRINTER).unwrap();
        let v3_insert = "INSERT INTO jobs (id, printer_id, state, title, origin, format,
                options_json, source_sha256, spool_document, render_time, labels_total,
                labels_sent, labels_confirmed, contains_secrets, reprint_safe, pause_reason,
                error_code, created_at, updated_at, expires_at)
             VALUES ('j1', 'p1', 'pending', 't', '{\"kind\":\"api\"}', '\"raw\"', '{}',
                     'h', NULL, 1, NULL, 0, 0, 0, 0, NULL, NULL, 1, 1, NULL)";
        let err = conn
            .execute(v3_insert, [])
            .expect_err("v3 insert must abort");
        assert!(
            err.to_string().contains("too old to write jobs"),
            "unexpected error: {err}"
        );
        let jobs: i64 = conn
            .query_row("SELECT COUNT(*) FROM jobs", [], |r| r.get(0))
            .unwrap();
        assert_eq!(jobs, 0);
        // A v4 writer states its schema version and succeeds.
        conn.execute_batch(
            "INSERT INTO jobs (id, printer_id, state, title, origin, format, options_json,
                               source_sha256, render_time, created_at, updated_at, writer_schema)
             VALUES ('j2', 'p1', 'pending', 't', '{\"kind\":\"api\"}', '\"raw\"', '{}',
                     'h', 1, 1, 1, 4)",
        )
        .unwrap();
        // The older binary's version check passes, which is why the guard exists.
        let version: i32 = conn
            .query_row(
                "SELECT COALESCE(MAX(version), 0) FROM schema_migrations",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(version >= 3);
    }

    #[test]
    fn batch_idempotency_unique() {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        conn.execute_batch(PRINTER).unwrap();
        batch_insert(&conn, "b1", Some("key-1")).unwrap();
        let err = batch_insert(&conn, "b2", Some("key-1")).expect_err("duplicate key");
        assert!(err.to_string().contains("UNIQUE"), "{err}");
        // NULL keys never collide; a different key is fine.
        batch_insert(&conn, "b3", None).unwrap();
        batch_insert(&conn, "b4", None).unwrap();
        batch_insert(&conn, "b5", Some("key-2")).unwrap();
        // Deleting the batch frees the key (the key lives as long as the row).
        conn.execute("DELETE FROM batches WHERE id = 'b1'", [])
            .unwrap();
        batch_insert(&conn, "b6", Some("key-1")).unwrap();
    }

    #[test]
    fn v4_pack_columns_default() {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        conn.execute_batch(PRINTER).unwrap();
        batch_insert(&conn, "b1", None).unwrap();
        let (kind, queue): (String, Option<i64>) = conn
            .query_row(
                "SELECT kind, queue_seq FROM batches WHERE id = 'b1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            (kind.as_str(), queue),
            ("batch", None),
            "old rows read as kind = batch"
        );
    }

    #[test]
    fn v4_batch_rows_unchanged() {
        let conn = Connection::open_in_memory().unwrap();
        migrate(&conn).unwrap();
        conn.execute_batch("PRAGMA foreign_keys = ON;").unwrap();
        conn.execute_batch(PRINTER).unwrap();
        batch_insert(&conn, "b1", None).unwrap();
        // A row written with only the batch-spec columns reads back with the
        // pack columns empty and the other defaults intact.
        conn.execute(
            "INSERT INTO batch_rows (batch_id, row_index, state) VALUES ('b1', 1, 'pending')",
            [],
        )
        .unwrap();
        let (attempts, member, group, chunk, job): (
            i64,
            Option<i64>,
            Option<i64>,
            Option<i64>,
            Option<String>,
        ) = conn
            .query_row(
                "SELECT attempts, member, group_no, chunk_no, job_id FROM batch_rows",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap();
        assert_eq!(
            (attempts, member, group, chunk, job),
            (0, None, None, None, None)
        );
        assert!(
            conn.execute(
                "INSERT INTO batch_rows (batch_id, row_index, state) VALUES ('b1', 0, 'pending')",
                [],
            )
            .is_err(),
            "row numbers are 1-based (RR-01)"
        );
        // Deleting the batch deletes its rows (ON DELETE CASCADE).
        conn.execute("DELETE FROM batches WHERE id = 'b1'", [])
            .unwrap();
        let rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM batch_rows", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 0);
    }
}

#[cfg(test)]
#[test]
#[allow(clippy::unwrap_used)]
fn v2_gains_counter_table_without_replaying_old_migrations() {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    migrate_to(&conn, 2).unwrap();
    migrate(&conn).unwrap();
    conn.execute(
        "INSERT INTO label_counters VALUES('template', '{\"serials\":7}')",
        [],
    )
    .unwrap();
    migrate(&conn).unwrap();
    let value: String = conn
        .query_row(
            "SELECT next_json FROM label_counters WHERE template_id='template'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(value, "{\"serials\":7}");
}
