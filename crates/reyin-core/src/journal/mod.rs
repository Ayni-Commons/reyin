//! The crash-safe job journal: SQLite (WAL, `synchronous = FULL`) behind a
//! dedicated thread, accessed over a channel so no `Mutex<Connection>` ever
//! crosses an `.await`.
//!
//! The job row and the spooled document are written and fsynced **before** the
//! first byte is sent; jobs with `contains_secrets = 1` never touch the spool
//! (see [`crate::journal::spool`]).

pub(crate) mod batches;
mod schema;
mod scrub;
pub(crate) mod spool;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Sender};

use rusqlite::OptionalExtension;

use time::OffsetDateTime;

use reyin_model::document::DocumentFormat;
use reyin_model::event::{JobState, PauseReason};
use reyin_model::ids::{JobId, PrinterId};
use reyin_model::media::MediaProfile;
use reyin_model::options::{PrintOptions, Roll};
use reyin_model::transport::DeviceAddress;
use reyin_model::{Error, ErrorCode};

use crate::ResumePolicyDefaults;
use crate::submit::{JobFilter, JobInfo, JobOrigin, PrinterInfo};

use self::spool::Spool;

/// A printer row as stored in the journal.
#[derive(Clone, Debug)]
pub(crate) struct PrinterRow {
    pub id: PrinterId,
    pub name: String,
    pub profile_id: String,
    pub address: DeviceAddress,
    pub serial: Option<String>,
    /// The stored settings layer, re-applied after a power loss.
    pub settings: PrintOptions,
    pub resume_policy: ResumePolicyDefaults,
    pub created: OffsetDateTime,
    pub last_seen: Option<OffsetDateTime>,
    pub needs_setup: bool,
}

/// What `jobs.source_sha256` holds for a `contains_secrets` job instead of a
/// digest: a digest of a document with secret values is value-derived data and
/// must never reach the disk (LP-822, CORE-S1).
pub(crate) const SECRET_JOB_SOURCE_MARKER: &str = "redacted";

/// A job row as stored in the journal (the single source of truth for job
/// state; the actor reloads it at every checkpoint so a crash never loses
/// more than the last flush).
#[derive(Clone, Debug)]
pub(crate) struct JobRow {
    pub id: JobId,
    pub printer: PrinterId,
    pub state: JobState,
    pub title: String,
    pub origin: JobOrigin,
    pub format: DocumentFormat,
    pub options: PrintOptions,
    pub source_sha256: String,
    /// Spool file holding the source document (`None` for in-memory secrets).
    pub spool_document: Option<PathBuf>,
    pub render_time: OffsetDateTime,
    pub labels_total: Option<u32>,
    pub labels_sent: u32,
    pub labels_confirmed: u32,
    pub contains_secrets: bool,
    pub reprint_safe: bool,
    pub pause_reason: Option<PauseReason>,
    pub error_code: Option<ErrorCode>,
    pub created: OffsetDateTime,
    pub updated: OffsetDateTime,
    pub expires: Option<OffsetDateTime>,
}

/// One type-erased operation on the connection thread.
type Op = Box<dyn FnOnce(&rusqlite::Connection) + Send + 'static>;

/// The journal handle; clones share the same connection thread.
#[derive(Clone)]
pub(crate) struct Journal {
    tx: Sender<Op>,
    /// The data directory lock. The journal thread holds a clone, so the lock
    /// also ends with the last handle; `shutdown` releases it explicitly.
    lock: Arc<std::sync::Mutex<Option<std::fs::File>>>,
}

/// Android denies opening system ancestors such as /data even though the
/// app-private data directory is writable; every other error is a real
/// durability failure and must propagate.
#[cfg(unix)]
fn ancestor_sync_error_is_ignored(error: &std::io::Error) -> bool {
    #[cfg(target_os = "android")]
    {
        error.kind() == std::io::ErrorKind::PermissionDenied
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = error;
        false
    }
}

/// How long `build` waits for a previous manager on the same directory to let
/// go: its journal thread ends a moment after the last handle drops.
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(2);

fn open_lock_file(data_dir: &Path) -> Result<(std::fs::File, std::path::PathBuf), Error> {
    std::fs::create_dir_all(data_dir).map_err(|e| crate::error::from_io("create data dir", e))?;
    let path = data_dir.join("manager.lock");
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options
        .open(&path)
        .map_err(|e| crate::error::from_io("open data dir lock", e))?;
    Ok((file, path))
}

fn in_use_error(data_dir: &Path) -> Error {
    crate::error::journal(format!(
        "another reyin manager or daemon is using {}; two managers on one data directory could print a job twice (stop the other one, or choose another data directory)",
        data_dir.display()
    ))
}

/// Take the exclusive lock on `<data_dir>/manager.lock` without waiting. Two
/// managers on one directory would each resume the same queued jobs and print
/// them twice, so a second one is refused.
#[cfg(test)]
fn lock_data_dir_now(data_dir: &Path) -> Result<std::fs::File, Error> {
    let (file, _) = open_lock_file(data_dir)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => Err(in_use_error(data_dir)),
        Err(std::fs::TryLockError::Error(e)) => Err(crate::error::from_io("lock data dir", e)),
    }
}

/// [`lock_data_dir_now`], but waits up to [`LOCK_WAIT`] for a manager that was
/// just dropped to release the directory. The wait is async, so tasks that still
/// hold the old journal keep running meanwhile.
pub(crate) async fn lock_data_dir(data_dir: &Path) -> Result<std::fs::File, Error> {
    let (file, _) = open_lock_file(data_dir)?;
    // Real time, not the runtime's clock: the old journal thread ends in real
    // time, and a paused test clock would skip the whole wait at once.
    let deadline = std::time::Instant::now() + LOCK_WAIT;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(std::fs::TryLockError::WouldBlock) => {
                if std::time::Instant::now() >= deadline {
                    return Err(in_use_error(data_dir));
                }
                let _ = tokio::task::spawn_blocking(|| {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                })
                .await;
            }
            Err(std::fs::TryLockError::Error(e)) => {
                // Some filesystems (network shares) and platforms cannot lock.
                // The directory worked before the lock existed, so go on
                // without it rather than refuse to start.
                tracing::warn!(error = %e, "data directory locking is unavailable; continuing without it");
                return Ok(file);
            }
        }
    }
}

impl Journal {
    /// Give the data directory back: another manager may open it from now on.
    /// Called by `Manager::shutdown`; harmless when repeated.
    pub(crate) fn release_lock(&self) {
        if let Ok(mut guard) = self.lock.lock() {
            guard.take();
        }
    }

    /// Open (or create) `<data_dir>/journal.sqlite`, run pending migrations
    /// and spawn the connection thread. Runs the migrations on the calling
    /// thread, so the caller should be in `spawn_blocking`.
    #[cfg(test)]
    pub(crate) fn open(data_dir: &Path) -> Result<(Journal, Spool), Error> {
        let lock = lock_data_dir_now(data_dir)?;
        Self::open_locked(data_dir, lock)
    }

    /// [`Journal::open`] for a caller that already holds the data directory
    /// lock (see [`lock_data_dir`]); the lock lives as long as the journal.
    pub(crate) fn open_locked(
        data_dir: &Path,
        lock: std::fs::File,
    ) -> Result<(Journal, Spool), Error> {
        std::fs::create_dir_all(data_dir)
            .map_err(|e| crate::error::from_io("create data dir", e))?;
        // `File::open` cannot open a folder on Windows, so the new entries are not flushed there yet.
        #[cfg(unix)]
        {
            // Sync each ancestor: create_dir_all may have just created several
            // directory entries, outside SQLite's own durability guarantees.
            for directory in data_dir.ancestors().skip(1) {
                let directory = if directory.as_os_str().is_empty() {
                    Path::new(".")
                } else {
                    directory
                };
                match std::fs::File::open(directory).and_then(|file| file.sync_all()) {
                    Ok(()) => {}
                    // Android denies opening system ancestors such as /data even
                    // though the app-private data directory is writable.
                    Err(error) if ancestor_sync_error_is_ignored(&error) => {}
                    Err(error) => {
                        return Err(crate::error::from_io(
                            "sync data directory ancestors",
                            error,
                        ));
                    }
                }
            }
        }
        let lock_cell = Arc::new(std::sync::Mutex::new(Some(lock)));
        let thread_lock = Arc::clone(&lock_cell);
        let path = data_dir.join("journal.sqlite");
        let (init_tx, init_rx) = mpsc::channel();
        let (tx, rx) = mpsc::channel::<Op>();
        std::thread::Builder::new()
            .name("reyin-journal".into())
            .spawn(move || {
                // Held for as long as the journal lives: the thread ends when the
                // last handle drops, and the lock goes with it.
                let _lock = thread_lock;
                let conn = match rusqlite::Connection::open(&path)
                    .map_err(crate::error::from_sqlite)
                    .and_then(setup)
                {
                    Ok(conn) => {
                        let _ = init_tx.send(Ok(()));
                        conn
                    }
                    Err(e) => {
                        let _ = init_tx.send(Err(e));
                        return;
                    }
                };
                // The thread exits (and the connection closes, checkpointing
                // the WAL) when the last handle drops.
                while let Ok(op) = rx.recv() {
                    op(&conn);
                }
            })
            .map_err(|e| crate::error::journal(format!("spawn journal thread: {e}")))?;
        init_rx
            .recv()
            .map_err(|e| crate::error::journal(format!("journal thread init: {e}")))??;
        Ok((
            Journal {
                tx,
                lock: lock_cell,
            },
            Spool::new(data_dir),
        ))
    }

    /// Run `work` on the connection thread.
    pub(crate) async fn call<T, F>(&self, work: F) -> Result<T, Error>
    where
        T: Send + 'static,
        F: FnOnce(&rusqlite::Connection) -> Result<T, Error> + Send + 'static,
    {
        let (rtx, rrx) = tokio::sync::oneshot::channel();
        let op: Op = Box::new(move |conn| {
            let _ = rtx.send(work(conn));
        });
        self.tx
            .send(op)
            .map_err(|_| crate::error::internal("journal thread is gone"))?;
        rrx.await
            .map_err(|_| crate::error::internal("journal thread dropped a reply"))?
    }

    // ---- printers --------------------------------------------------------

    pub(crate) async fn upsert_printer(&self, row: &PrinterRow) -> Result<(), Error> {
        let row = row.clone();
        self.call(move |c| queries::upsert_printer(c, &row)).await
    }

    pub(crate) async fn printer_row(&self, id: &PrinterId) -> Result<PrinterRow, Error> {
        let id = id.clone();
        self.call(move |c| queries::printer(c, &id)).await
    }

    pub(crate) async fn printer(&self, id: &PrinterId) -> Result<PrinterInfo, Error> {
        Ok(self.printer_row(id).await?.into())
    }

    pub(crate) async fn printers(&self) -> Result<Vec<PrinterRow>, Error> {
        self.call(queries::printers).await
    }

    /// Record that the device was seen now.
    pub(crate) async fn touch_printer(&self, id: &PrinterId) -> Result<(), Error> {
        let id = id.clone();
        self.call(move |c| {
            c.execute(
                "UPDATE printers SET last_seen_at = ?2 WHERE id = ?1",
                rusqlite::params![id.0, now()],
            )
            .map_err(crate::error::from_sqlite)?;
            Ok(())
        })
        .await
    }

    /// Remove a printer, its jobs and its batches in one transaction (`jobs`
    /// has no cascade; the spool directories are removed by the caller).
    /// Returns the ids of the deleted batches, whose spool directories the
    /// caller also removes.
    pub(crate) async fn delete_printer(&self, id: &PrinterId) -> Result<Vec<String>, Error> {
        let id = id.clone();
        self.call(move |c| {
            let tx = c
                .unchecked_transaction()
                .map_err(crate::error::from_sqlite)?;
            tx.execute(
                "DELETE FROM jobs WHERE printer_id = ?1",
                rusqlite::params![id.0],
            )
            .map_err(crate::error::from_sqlite)?;
            let batches = batches::delete_for_printer(&tx, &id.0)?;
            tx.execute(
                "DELETE FROM printers WHERE id = ?1",
                rusqlite::params![id.0],
            )
            .map_err(crate::error::from_sqlite)?;
            tx.commit().map_err(crate::error::from_sqlite)?;
            Ok(batches)
        })
        .await
    }

    // ---- media assignments ----------------------------------------------

    pub(crate) async fn set_media(
        &self,
        printer: &PrinterId,
        roll: Roll,
        media: &MediaProfile,
    ) -> Result<(), Error> {
        let printer = printer.clone();
        let media_json = serde_json::to_string(media)
            .map_err(|e| crate::error::internal(format!("serialize media profile: {e}")))?;
        self.call(move |c| {
            c.execute(
                "INSERT INTO media_assignments (printer_id, roll, media_json)
                 VALUES (?1, ?2, ?3)
                 ON CONFLICT (printer_id, roll) DO UPDATE SET media_json = ?3",
                rusqlite::params![printer.0, roll_key(roll), media_json],
            )
            .map_err(crate::error::from_sqlite)?;
            Ok(())
        })
        .await
    }

    pub(crate) async fn media(
        &self,
        printer: &PrinterId,
        roll: Roll,
    ) -> Result<Option<MediaProfile>, Error> {
        let printer = printer.clone();
        self.call(move |c| {
            let json: Option<String> = c
                .query_row(
                    "SELECT media_json FROM media_assignments WHERE printer_id = ?1 AND roll = ?2",
                    rusqlite::params![printer.0, roll_key(roll)],
                    |r| r.get(0),
                )
                .optional()
                .map_err(crate::error::from_sqlite)?;
            json.map(|j| {
                serde_json::from_str(&j)
                    .map_err(|e| crate::error::journal(format!("corrupt media profile: {e}")))
            })
            .transpose()
        })
        .await
    }

    /// Select the oldest queued job directly, before applying a row limit.
    pub(crate) async fn next_pending(&self, printer: &PrinterId) -> Result<Option<JobRow>, Error> {
        let printer = printer.clone();
        self.call(move |c| queries::next_pending(c, &printer)).await
    }

    // ---- jobs ------------------------------------------------------------

    /// Insert the row (state `pending` or `held`); the job is durably queued
    /// once this returns.
    pub(crate) async fn insert_job(&self, row: &JobRow) -> Result<(), Error> {
        let row = row.clone();
        #[cfg(all(test, feature = "formats"))]
        crate::crash_tests::checkpoint("journal-before-insert");
        self.call(move |c| queries::insert_job(c, &row)).await?;
        #[cfg(all(test, feature = "formats"))]
        crate::crash_tests::checkpoint("journal-inserted");
        Ok(())
    }

    /// Write the full row back (state transitions, pause reasons).
    pub(crate) async fn update_job(&self, row: &JobRow) -> Result<(), Error> {
        let mut row = row.clone();
        row.updated = OffsetDateTime::now_utc();
        self.call(move |c| queries::update_job(c, &row)).await
    }

    /// Write an expired job and hold the jobs of its batch still pending at its printer,
    /// in one transaction (see [`queries::expire_job`]). Returns the jobs held.
    pub(crate) async fn expire_job(&self, row: &JobRow) -> Result<Vec<JobId>, Error> {
        let mut row = row.clone();
        row.updated = OffsetDateTime::now_utc();
        let now = row.updated.unix_timestamp();
        self.call(move |c| queries::expire_job(c, &row, now)).await
    }

    /// Progress-only update (sent/confirmed), cheap and frequent.
    pub(crate) async fn set_progress(
        &self,
        id: JobId,
        sent: u32,
        confirmed: u32,
    ) -> Result<(), Error> {
        self.call(move |c| {
            c.execute(
                "UPDATE jobs SET labels_sent = ?2, labels_confirmed = ?3, updated_at = ?4
                 WHERE id = ?1",
                rusqlite::params![id.0.to_string(), sent, confirmed, now()],
            )
            .map_err(crate::error::from_sqlite)?;
            Ok(())
        })
        .await
    }

    pub(crate) async fn job_row(&self, id: &JobId) -> Result<JobRow, Error> {
        let id = *id;
        self.call(move |c| queries::job(c, &id)).await
    }

    pub(crate) async fn job(&self, id: &JobId) -> Result<JobInfo, Error> {
        Ok(self.job_row(id).await?.into())
    }

    pub(crate) async fn jobs(&self, filter: &JobFilter) -> Result<Vec<JobInfo>, Error> {
        let filter = filter.clone();
        self.call(move |c| queries::jobs(c, &filter)).await
    }

    pub(crate) async fn jobs_in_states(&self, states: &[JobState]) -> Result<Vec<JobRow>, Error> {
        let states = states.to_vec();
        self.call(move |c| {
            let placeholders = states.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            let mut stmt = c
                .prepare(&format!(
                    "SELECT {JOB_COLS} FROM jobs WHERE state IN ({placeholders}) ORDER BY created_at"
                ))
                .map_err(crate::error::from_sqlite)?;
            let texts: Vec<String> = states.iter().map(|s| queries::state_text(*s)).collect();
            let params: Vec<&dyn rusqlite::ToSql> =
                texts.iter().map(|t| t as &dyn rusqlite::ToSql).collect();
            let rows = stmt
                .query_map(rusqlite::params_from_iter(params), |r| {
                    queries::job_from_row(r)
                })
                .map_err(crate::error::from_sqlite)?;
            rows.collect::<Result<Vec<_>, _>>()
                .map_err(crate::error::from_sqlite)
        })
        .await
    }

    pub(crate) async fn record_event(
        &self,
        job: JobId,
        kind: &str,
        detail: serde_json::Value,
    ) -> Result<(), Error> {
        let kind = kind.to_string();
        let detail = detail.to_string();
        self.call(move |c| {
            c.execute(
                "INSERT INTO job_events (job_id, at, kind, detail_json) VALUES (?1, ?2, ?3, ?4)",
                rusqlite::params![job.0.to_string(), now(), kind, detail],
            )
            .map_err(crate::error::from_sqlite)?;
            Ok(())
        })
        .await
    }

    /// Delete terminal jobs older than `cutoff`; returns their ids so the
    /// caller can drop any leftover spool directories.
    pub(crate) async fn prune(&self, cutoff: OffsetDateTime) -> Result<Vec<JobId>, Error> {
        self.call(move |c| {
            let mut stmt = c
                .prepare(
                    "SELECT id FROM jobs
                     WHERE state IN ('completed', 'canceled', 'failed') AND updated_at < ?1
                       AND (origin_batch IS NULL OR origin_batch NOT IN (SELECT id FROM batches
                            WHERE state NOT IN ('canceled', 'completed',
                                                'completed_with_failures', 'failed')))",
                )
                .map_err(crate::error::from_sqlite)?;
            let ids = stmt
                .query_map(rusqlite::params![cutoff.unix_timestamp()], |r| {
                    r.get::<_, String>(0)
                })
                .map_err(crate::error::from_sqlite)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(crate::error::from_sqlite)?;
            c.execute(
                "DELETE FROM jobs WHERE state IN ('completed', 'canceled', 'failed')
                 AND updated_at < ?1
                 AND (origin_batch IS NULL OR origin_batch NOT IN (SELECT id FROM batches
                      WHERE state NOT IN ('canceled', 'completed',
                                          'completed_with_failures', 'failed')))",
                rusqlite::params![cutoff.unix_timestamp()],
            )
            .map_err(crate::error::from_sqlite)?;
            ids.iter()
                .map(|s| {
                    s.parse::<ulid::Ulid>()
                        .map(JobId)
                        .map_err(|e| crate::error::journal(format!("bad job id in journal: {e}")))
                })
                .collect()
        })
        .await
    }
}

/// The journal and its spool, shared by the manager and every actor.
#[derive(Clone)]
pub(crate) struct Shared {
    pub journal: Journal,
    pub spool: Spool,
}

impl Shared {
    pub(crate) fn new(journal: Journal, spool: Spool) -> Arc<Shared> {
        Arc::new(Shared { journal, spool })
    }
}

fn now() -> i64 {
    OffsetDateTime::now_utc().unix_timestamp()
}

fn roll_key(roll: Roll) -> String {
    match roll {
        Roll::Main => "main".into(),
        Roll::Index(n) => format!("index-{n}"),
        Roll::Auto => "auto".into(),
    }
}

fn setup(conn: rusqlite::Connection) -> Result<rusqlite::Connection, Error> {
    // First, and read-only: a journal from a newer reyin is never touched.
    schema::refuse_newer(&conn)?;
    conn.pragma_update(None, "journal_mode", "WAL")
        .map_err(crate::error::from_sqlite)?;
    conn.pragma_update(None, "synchronous", "FULL")
        .map_err(crate::error::from_sqlite)?;
    conn.pragma_update(None, "busy_timeout", 5000_i32)
        .map_err(crate::error::from_sqlite)?;
    conn.pragma_update(None, "foreign_keys", true)
        .map_err(crate::error::from_sqlite)?;
    // Overwrite freed and replaced content, so a scrubbed value does not linger
    // in free pages of the database file.
    conn.pragma_update(None, "secure_delete", true)
        .map_err(crate::error::from_sqlite)?;
    schema::migrate(&conn)?;
    scrub::run_once(&conn)?;
    Ok(conn)
}

pub(crate) mod queries;

/// Column list shared by the row mapper and the filtered selects.
pub(crate) const JOB_COLS: &str = "id, printer_id, state, title, origin, format, options_json,
    source_sha256, spool_document, render_time, labels_total, labels_sent, labels_confirmed,
    contains_secrets, reprint_safe, pause_reason, error_code, created_at, updated_at, expires_at";
#[cfg(all(test, unix))]
mod ancestor_sync_policy {
    use super::ancestor_sync_error_is_ignored;

    #[test]
    fn permission_denied_is_only_ignored_on_android() {
        let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
        assert_eq!(
            ancestor_sync_error_is_ignored(&denied),
            cfg!(target_os = "android")
        );
        let io = std::io::Error::from(std::io::ErrorKind::Other);
        assert!(!ancestor_sync_error_is_ignored(&io));
    }
}
