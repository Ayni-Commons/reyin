//! SQL queries and row mappings for the journal.

use rusqlite::{Connection, OptionalExtension, Row};
use serde::de::DeserializeOwned;
use time::OffsetDateTime;

use reyin_model::event::{JobState, PauseReason};
use reyin_model::ids::{JobId, PrinterId};
use reyin_model::{Error, ErrorCode};

use crate::journal::{JOB_COLS, JobRow, PrinterRow};
use crate::submit::{JobFilter, JobInfo, PrinterInfo};

/// A row cell failed to deserialize; wrap as a rusqlite conversion failure.
#[derive(Debug)]
struct BadRow(String);

impl std::fmt::Display for BadRow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for BadRow {}

pub(crate) fn bad_row(idx: usize, message: impl std::fmt::Display) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        idx,
        rusqlite::types::Type::Text,
        Box::new(BadRow(message.to_string())),
    )
}

fn get_json<T: DeserializeOwned>(row: &Row, idx: usize) -> Result<T, rusqlite::Error> {
    let text: String = row.get(idx)?;
    serde_json::from_str(&text).map_err(|e| bad_row(idx, e))
}

pub(crate) fn get_time(row: &Row, idx: usize) -> Result<OffsetDateTime, rusqlite::Error> {
    let secs: i64 = row.get(idx)?;
    OffsetDateTime::from_unix_timestamp(secs).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(idx, rusqlite::types::Type::Integer, Box::new(e))
    })
}

fn get_opt_time(row: &Row, idx: usize) -> Result<Option<OffsetDateTime>, rusqlite::Error> {
    let secs: Option<i64> = row.get(idx)?;
    secs.map(|s| {
        OffsetDateTime::from_unix_timestamp(s).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(
                idx,
                rusqlite::types::Type::Integer,
                Box::new(e),
            )
        })
    })
    .transpose()
}

/// The kebab-case string for a job state (matches the `JobState` serde form).
pub(crate) fn state_text(state: JobState) -> String {
    serde_json::to_string(&state)
        .map(|s| s.trim_matches('"').to_string())
        .unwrap_or_else(|_| "pending".into())
}

fn printer_from_row(r: &Row) -> Result<PrinterRow, rusqlite::Error> {
    Ok(PrinterRow {
        id: PrinterId(r.get(0)?),
        name: r.get(1)?,
        profile_id: r.get(2)?,
        address: get_json(r, 3)?,
        serial: r.get(4)?,
        settings: get_json(r, 5)?,
        resume_policy: get_json(r, 6)?,
        created: get_time(r, 7)?,
        last_seen: get_opt_time(r, 8)?,
        needs_setup: r.get::<_, i64>(9)? != 0,
    })
}

pub(crate) fn upsert_printer(c: &Connection, row: &PrinterRow) -> Result<(), Error> {
    let address = serde_json::to_string(&row.address)
        .map_err(|e| crate::error::journal(format!("serialize address: {e}")))?;
    let kind = serde_json::to_string(&row.address.kind)
        .map_err(|e| crate::error::journal(format!("serialize transport kind: {e}")))?;
    let settings = serde_json::to_string(&row.settings)
        .map_err(|e| crate::error::journal(format!("serialize settings: {e}")))?;
    let policy = serde_json::to_string(&row.resume_policy)
        .map_err(|e| crate::error::journal(format!("serialize resume policy: {e}")))?;
    c.execute(
        "INSERT INTO printers (id, name, profile_id, address, transport, serial,
                               settings_json, resume_policy_json, created_at, last_seen_at,
                               needs_setup)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
         ON CONFLICT (id) DO UPDATE SET name = ?2, profile_id = ?3, address = ?4,
           transport = ?5, serial = ?6, settings_json = ?7, resume_policy_json = ?8,
           last_seen_at = ?10, needs_setup = ?11",
        rusqlite::params![
            row.id.0,
            row.name,
            row.profile_id,
            address,
            kind,
            row.serial,
            settings,
            policy,
            row.created.unix_timestamp(),
            row.last_seen.map(|t| t.unix_timestamp()),
            row.needs_setup as i64,
        ],
    )
    .map_err(crate::error::from_sqlite)?;
    Ok(())
}

const PRINTER_COLS: &str = "id, name, profile_id, address, serial, settings_json,
    resume_policy_json, created_at, last_seen_at, needs_setup";

pub(crate) fn printer(c: &Connection, id: &PrinterId) -> Result<PrinterRow, Error> {
    c.query_row(
        &format!("SELECT {PRINTER_COLS} FROM printers WHERE id = ?1"),
        rusqlite::params![id.0],
        printer_from_row,
    )
    .optional()
    .map_err(crate::error::from_sqlite)?
    .ok_or_else(|| {
        Error::new(
            ErrorCode::EPrinterNotFound,
            format!("no such printer: {}", id.0),
        )
    })
}

pub(crate) fn printers(c: &Connection) -> Result<Vec<PrinterRow>, Error> {
    let mut stmt = c
        .prepare(&format!("SELECT {PRINTER_COLS} FROM printers ORDER BY id"))
        .map_err(crate::error::from_sqlite)?;
    let rows = stmt
        .query_map([], printer_from_row)
        .map_err(crate::error::from_sqlite)?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(crate::error::from_sqlite)
}

/// Whether a job already carries `(batch, chunk)` as its origin.
pub(crate) fn batch_chunk_taken(c: &Connection, batch: &str, chunk: i64) -> Result<bool, Error> {
    let n: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM jobs WHERE origin_batch = ?1 AND origin_chunk = ?2",
            rusqlite::params![batch, chunk],
            |r| r.get(0),
        )
        .map_err(crate::error::from_sqlite)?;
    Ok(n != 0)
}

/// The refusal of a second job for one batch chunk (the idempotency of chunk submission).
/// It names no batch id and no value.
pub(crate) fn chunk_taken() -> Error {
    Error::new(
        ErrorCode::EBatchIdempotencyConflict,
        "a job already exists for this batch chunk",
    )
}

pub(crate) fn insert_job(c: &Connection, row: &JobRow) -> Result<(), Error> {
    let (format, options, origin) = job_json(row)?;
    let (origin_batch, origin_chunk) = origin_columns(&row.origin)?;
    // One job per batch chunk, enforced where the row is written (the journal thread is the
    // only writer, so the check and the insert cannot interleave with another submit).
    if let (Some(batch), Some(chunk)) = (&origin_batch, origin_chunk)
        && batch_chunk_taken(c, batch, chunk)?
    {
        return Err(chunk_taken());
    }
    let pause = row
        .pause_reason
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| crate::error::journal(format!("serialize pause reason: {e}")))?;
    // A job submitted held joins the end of the print queue (CORE-Q1).
    let queue_seq = if row.state == JobState::Held {
        Some(next_queue_seq(c)?)
    } else {
        None
    };
    c.execute(
        "INSERT INTO jobs (id, printer_id, state, title, origin, format, options_json,
                           source_sha256, spool_document, render_time, labels_total,
                           labels_sent, labels_confirmed, contains_secrets, reprint_safe,
                           pause_reason, error_code, created_at, updated_at, expires_at,
                           origin_batch, origin_chunk, queue_seq, writer_schema)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17,
                 ?18, ?19, ?20, ?21, ?22, ?23, ?24)",
        rusqlite::params![
            row.id.0.to_string(),
            row.printer.0,
            state_text(row.state),
            row.title,
            origin,
            format,
            options,
            row.source_sha256,
            row.spool_document
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned()),
            row.render_time.unix_timestamp(),
            row.labels_total,
            row.labels_sent,
            row.labels_confirmed,
            row.contains_secrets as i64,
            row.reprint_safe as i64,
            pause,
            row.error_code.map(|c| c.as_str()),
            row.created.unix_timestamp(),
            row.updated.unix_timestamp(),
            row.expires.map(|t| t.unix_timestamp()),
            origin_batch,
            origin_chunk,
            queue_seq,
            crate::journal::schema::SCHEMA_VERSION,
        ],
    )
    .map_err(crate::error::from_sqlite)?;
    Ok(())
}

/// The next position at the end of the print queue: one sequence shared by
/// held jobs and batches (label packs spec, LP-410).
pub(crate) fn next_queue_seq(c: &Connection) -> Result<i64, Error> {
    let max: Option<i64> = c
        .query_row(
            "SELECT MAX(m) FROM (SELECT MAX(queue_seq) AS m FROM jobs
                                 UNION ALL SELECT MAX(queue_seq) FROM batches)",
            [],
            |r| r.get(0),
        )
        .map_err(crate::error::from_sqlite)?;
    max.unwrap_or(0)
        .checked_add(1)
        .ok_or_else(|| crate::error::journal("queue sequence overflow"))
}

/// `origin_batch` and `origin_chunk`, derived from the origin JSON (the JSON
/// stays the source of truth; spec CORE-2).
pub(crate) fn origin_columns(
    origin: &crate::submit::JobOrigin,
) -> Result<(Option<String>, Option<i64>), Error> {
    let value = serde_json::to_value(origin)
        .map_err(|e| crate::error::journal(format!("serialize origin: {e}")))?;
    if value.get("kind").and_then(serde_json::Value::as_str) != Some("batch") {
        return Ok((None, None));
    }
    let batch = value
        .get("batch")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| crate::error::journal("batch origin without a batch id"))?;
    let chunk = value
        .get("chunk")
        .and_then(serde_json::Value::as_i64)
        .ok_or_else(|| crate::error::journal("batch origin without a chunk number"))?;
    Ok((Some(batch), Some(chunk)))
}

fn job_json(row: &JobRow) -> Result<(String, String, String), Error> {
    let format = serde_json::to_string(&row.format)
        .map_err(|e| crate::error::journal(format!("serialize format: {e}")))?;
    let options = serde_json::to_string(&row.options)
        .map_err(|e| crate::error::journal(format!("serialize options: {e}")))?;
    let origin = serde_json::to_string(&row.origin)
        .map_err(|e| crate::error::journal(format!("serialize origin: {e}")))?;
    Ok((format, options, origin))
}

pub(crate) fn update_job(c: &Connection, row: &JobRow) -> Result<(), Error> {
    let (format, options, origin) = job_json(row)?;
    let (origin_batch, origin_chunk) = origin_columns(&row.origin)?;
    let pause = row
        .pause_reason
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| crate::error::journal(format!("serialize pause reason: {e}")))?;
    let n = c
        .execute(
            "UPDATE jobs SET printer_id = ?2, state = ?3, title = ?4, origin = ?5, format = ?6,
                 options_json = ?7, source_sha256 = ?8, spool_document = ?9, render_time = ?10,
                 labels_total = ?11, labels_sent = ?12, labels_confirmed = ?13,
                 contains_secrets = ?14, reprint_safe = ?15, pause_reason = ?16,
                 error_code = ?17, created_at = ?18, updated_at = ?19, expires_at = ?20,
                 origin_batch = ?21, origin_chunk = ?22
             WHERE id = ?1",
            rusqlite::params![
                row.id.0.to_string(),
                row.printer.0,
                state_text(row.state),
                row.title,
                origin,
                format,
                options,
                row.source_sha256,
                row.spool_document
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned()),
                row.render_time.unix_timestamp(),
                row.labels_total,
                row.labels_sent,
                row.labels_confirmed,
                row.contains_secrets as i64,
                row.reprint_safe as i64,
                pause,
                row.error_code.map(|c| c.as_str()),
                row.created.unix_timestamp(),
                row.updated.unix_timestamp(),
                row.expires.map(|t| t.unix_timestamp()),
                origin_batch,
                origin_chunk,
            ],
        )
        .map_err(crate::error::from_sqlite)?;
    if n == 0 {
        return Err(Error::new(
            ErrorCode::EJobNotFound,
            format!("no such job: {}", row.id.0),
        ));
    }
    Ok(())
}

/// Map a `jobs` row to [`JobRow`]; the column order matches [`JOB_COLS`].
pub(crate) fn job_from_row(r: &Row) -> Result<JobRow, rusqlite::Error> {
    let id_text: String = r.get(0)?;
    let state_text: String = r.get(2)?;
    let pause_text: Option<String> = r.get(15)?;
    let error_text: Option<String> = r.get(16)?;
    Ok(JobRow {
        id: JobId(
            id_text
                .parse()
                .map_err(|e: ulid::DecodeError| bad_row(0, e))?,
        ),
        printer: PrinterId(r.get(1)?),
        state: serde_json::from_str(&format!("\"{state_text}\""))
            .map_err(|e: serde_json::Error| bad_row(2, e))?,
        title: r.get(3)?,
        origin: get_json(r, 4)?,
        format: get_json(r, 5)?,
        options: get_json(r, 6)?,
        source_sha256: r.get(7)?,
        spool_document: r.get::<_, Option<String>>(8)?.map(Into::into),
        render_time: get_time(r, 9)?,
        labels_total: r.get(10)?,
        labels_sent: r.get(11)?,
        labels_confirmed: r.get(12)?,
        contains_secrets: r.get::<_, i64>(13)? != 0,
        reprint_safe: r.get::<_, i64>(14)? != 0,
        pause_reason: pause_text
            .map(|t| serde_json::from_str(&t))
            .transpose()
            .map_err(|e: serde_json::Error| bad_row(15, e))?,
        error_code: error_text
            .map(|t| serde_json::from_str(&format!("\"{t}\"")))
            .transpose()
            .map_err(|e: serde_json::Error| bad_row(16, e))?,
        created: get_time(r, 17)?,
        updated: get_time(r, 18)?,
        expires: get_opt_time(r, 19)?,
    })
}

pub(crate) fn job(c: &Connection, id: &JobId) -> Result<JobRow, Error> {
    c.query_row(
        &format!("SELECT {JOB_COLS} FROM jobs WHERE id = ?1"),
        rusqlite::params![id.0.to_string()],
        job_from_row,
    )
    .optional()
    .map_err(crate::error::from_sqlite)?
    .ok_or_else(|| Error::new(ErrorCode::EJobNotFound, format!("no such job: {}", id.0)))
}

/// Held jobs in print-queue order: those with a sequence first (ascending),
/// then any without one by creation time (CORE-Q1).
pub(crate) fn held_jobs(c: &Connection) -> Result<Vec<JobRow>, Error> {
    let mut stmt = c
        .prepare(&format!(
            "SELECT {JOB_COLS} FROM jobs WHERE state = 'held'
             ORDER BY queue_seq IS NULL, queue_seq, created_at, id"
        ))
        .map_err(crate::error::from_sqlite)?;
    let rows = stmt
        .query_map([], job_from_row)
        .map_err(crate::error::from_sqlite)?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(crate::error::from_sqlite)
}

/// Set the queue position of one job.
pub(crate) fn set_job_queue_seq(c: &Connection, id: &JobId, seq: i64) -> Result<(), Error> {
    let n = c
        .execute(
            "UPDATE jobs SET queue_seq = ?2 WHERE id = ?1",
            rusqlite::params![id.0.to_string(), seq],
        )
        .map_err(crate::error::from_sqlite)?;
    if n == 0 {
        return Err(Error::new(
            ErrorCode::EJobNotFound,
            format!("no such job: {}", id.0),
        ));
    }
    Ok(())
}

/// The queue position of one job, if it has one.
pub(crate) fn job_queue_seq(c: &Connection, id: &JobId) -> Result<Option<i64>, Error> {
    c.query_row(
        "SELECT queue_seq FROM jobs WHERE id = ?1",
        [id.0.to_string()],
        |r| r.get::<_, Option<i64>>(0),
    )
    .optional()
    .map_err(crate::error::from_sqlite)?
    .ok_or_else(|| Error::new(ErrorCode::EJobNotFound, format!("no such job: {}", id.0)))
}

/// Write the expired job `row` (already `held`, reason `expired`) and, in the same
/// transaction, hold with that reason every job of the same batch still pending at its
/// printer. Returns the jobs held that way.
///
/// One transaction, so the printer is never free while those jobs are still pending: a
/// crash leaves either both writes or neither (and a restart holds every pending job).
pub(crate) fn expire_job(c: &Connection, row: &JobRow, now: i64) -> Result<Vec<JobId>, Error> {
    let tx = c
        .unchecked_transaction()
        .map_err(crate::error::from_sqlite)?;
    update_job(&tx, row)?;
    let mut held = Vec::new();
    if let (Some(batch), _) = origin_columns(&row.origin)? {
        let reason = serde_json::to_string(&PauseReason::Expired)
            .map_err(|e| crate::error::journal(format!("serialize pause reason: {e}")))?;
        let mut stmt = tx
            .prepare(
                "UPDATE jobs SET state = 'held', pause_reason = ?3, updated_at = ?4
                 WHERE printer_id = ?1 AND origin_batch = ?2 AND state = 'pending'
                 RETURNING id",
            )
            .map_err(crate::error::from_sqlite)?;
        let ids = stmt
            .query_map(rusqlite::params![row.printer.0, batch, reason, now], |r| {
                let id: String = r.get(0)?;
                id.parse().map(JobId).map_err(|e| bad_row(0, e))
            })
            .map_err(crate::error::from_sqlite)?;
        for id in ids {
            held.push(id.map_err(crate::error::from_sqlite)?);
        }
    }
    tx.commit().map_err(crate::error::from_sqlite)?;
    Ok(held)
}

/// FIFO selection must happen in SQL; reversing a one-row newest-first result
/// cannot recover the oldest pending job.
pub(crate) fn next_pending(c: &Connection, printer: &PrinterId) -> Result<Option<JobRow>, Error> {
    c.query_row(&format!("SELECT {JOB_COLS} FROM jobs WHERE printer_id=?1 AND state='pending' ORDER BY rowid ASC LIMIT 1"),
        [&printer.0], job_from_row).optional().map_err(crate::error::from_sqlite)
}

pub(crate) fn jobs(c: &Connection, filter: &JobFilter) -> Result<Vec<JobInfo>, Error> {
    let mut sql = format!("SELECT {JOB_COLS} FROM jobs WHERE 1=1");
    if filter.printer.is_some() {
        sql.push_str(" AND printer_id = ?");
    }
    if !filter.states.is_empty() {
        let placeholders = filter
            .states
            .iter()
            .map(|_| "?")
            .collect::<Vec<_>>()
            .join(",");
        sql.push_str(&format!(" AND state IN ({placeholders})"));
    }
    if filter.before.is_some() {
        sql.push_str(" AND (created_at, id) < (SELECT created_at, id FROM jobs WHERE id = ?)");
    }
    sql.push_str(" ORDER BY created_at DESC, id DESC");
    if filter.limit > 0 {
        sql.push_str(" LIMIT ?");
    }
    let mut stmt = c.prepare(&sql).map_err(crate::error::from_sqlite)?;
    let mut params: Vec<Box<dyn rusqlite::ToSql>> = Vec::new();
    if let Some(p) = &filter.printer {
        params.push(Box::new(p.0.clone()));
    }
    for s in &filter.states {
        params.push(Box::new(state_text(*s)));
    }
    if let Some(b) = &filter.before {
        params.push(Box::new(b.0.to_string()));
    }
    if filter.limit > 0 {
        params.push(Box::new(i64::from(filter.limit)));
    }
    let rows = stmt
        .query_map(rusqlite::params_from_iter(params), job_from_row)
        .map_err(crate::error::from_sqlite)?;
    let rows = rows
        .collect::<Result<Vec<_>, _>>()
        .map_err(crate::error::from_sqlite)?;
    Ok(rows.into_iter().map(JobInfo::from).collect())
}

impl From<PrinterRow> for PrinterInfo {
    fn from(r: PrinterRow) -> Self {
        PrinterInfo {
            id: r.id,
            name: r.name,
            profile_id: r.profile_id,
            address: r.address,
            state: reyin_model::status::PrinterState::Idle,
            needs_setup: r.needs_setup,
            last_seen: r.last_seen,
        }
    }
}

impl From<JobRow> for JobInfo {
    fn from(r: JobRow) -> Self {
        JobInfo {
            id: r.id,
            printer: r.printer,
            state: r.state,
            pause_reason: r.pause_reason,
            title: r.title,
            origin: r.origin,
            labels_total: r.labels_total,
            labels_sent: r.labels_sent,
            labels_confirmed: r.labels_confirmed,
            error: r.error_code,
            created: r.created,
            updated: r.updated,
        }
    }
}

#[cfg(test)]
#[test]
#[allow(clippy::unwrap_used)]
fn fifo_ties_follow_insertion_not_random_ulid_suffixes() {
    let c = Connection::open_in_memory().unwrap();
    crate::journal::schema::migrate(&c).unwrap();
    c.execute_batch("INSERT INTO printers(id,name,profile_id,address,transport,created_at) VALUES('p','P','generic-zpl-203','{\"kind\":\"sim\",\"address\":\"p\"}','sim',1)").unwrap();
    for value in [2u128, 1u128] {
        let id = ulid::Ulid::from(value).to_string();
        c.execute("INSERT INTO jobs(id,printer_id,state,title,origin,format,options_json,source_sha256,render_time,created_at,updated_at,writer_schema) VALUES(?1,'p','pending','job','{\"kind\":\"api\"}','\"png\"','{}','hash',1,1,1,4)", [&id]).unwrap();
    }
    let selected = next_pending(&c, &PrinterId("p".into())).unwrap().unwrap();
    assert_eq!(selected.id.0, ulid::Ulid::from(2u128));
}
