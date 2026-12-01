//! SQL for the batch tables (schema v4). Every function runs on the journal
//! thread and takes the connection; the public API is [`crate::BatchLog`].
//!
//! Row text never holds record values: only indexes, states, codes, job ids
//! and counts (spec BAT-55).

use rusqlite::{Connection, OptionalExtension, Row};
use time::OffsetDateTime;

use reyin_model::ids::{JobId, PrinterId};
use reyin_model::{Error, ErrorCode};

use crate::batch_log::{
    BatchKind, BatchRecord, BatchRowRecord, BatchState, NewBatch, NewRow, RowCounts, RowFilter,
    RowState, RowUpdate,
};
use crate::journal::queries::{bad_row, get_time};

const BATCH_COLS: &str = "id, title, kind, template_id, printer_id, state, pause_reason,
    chunk_size, copies, render_time, options_json, template_sha256, idempotency_key, row_total,
    label_total, source_sha256, mapping_sha256, records_sha256, resumable, contains_secrets,
    queue_seq, error_code, created_at, updated_at, last_chunk";

fn now() -> i64 {
    OffsetDateTime::now_utc().unix_timestamp()
}

fn state_error(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::EBatchState, message)
}

fn not_found(id: &str) -> Error {
    Error::new(ErrorCode::EBatchNotFound, format!("no such batch: {id}"))
}

fn sql(e: rusqlite::Error) -> Error {
    crate::error::from_sqlite(e)
}

fn code_text(code: Option<ErrorCode>) -> Option<&'static str> {
    code.map(ErrorCode::as_str)
}

fn parse_code(idx: usize, text: Option<String>) -> Result<Option<ErrorCode>, rusqlite::Error> {
    text.map(|t| serde_json::from_str::<ErrorCode>(&format!("\"{t}\"")))
        .transpose()
        .map_err(|e| bad_row(idx, e))
}

fn parse_job(idx: usize, text: Option<String>) -> Result<Option<JobId>, rusqlite::Error> {
    text.map(|t| {
        t.parse::<ulid::Ulid>()
            .map(JobId)
            .map_err(|e| bad_row(idx, e))
    })
    .transpose()
}

fn batch_exists(c: &Connection, id: &str) -> Result<(), Error> {
    let found: Option<i64> = c
        .query_row("SELECT 1 FROM batches WHERE id = ?1", [id], |r| r.get(0))
        .optional()
        .map_err(sql)?;
    found.map(|_| ()).ok_or_else(|| not_found(id))
}

fn touch(c: &Connection, id: &str) -> Result<(), Error> {
    c.execute(
        "UPDATE batches SET updated_at = ?2 WHERE id = ?1",
        rusqlite::params![id, now()],
    )
    .map_err(sql)?;
    Ok(())
}

/// Insert the batch row and all its row records in one transaction.
pub(crate) fn insert(
    c: &Connection,
    id: &str,
    batch: &NewBatch,
    rows: &[NewRow],
    template_sha256: &str,
    records_sha256: Option<&str>,
) -> Result<(), Error> {
    let tx = c.unchecked_transaction().map_err(sql)?;
    let printer: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM printers WHERE id = ?1",
            [&batch.printer.0],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql)?;
    if printer.is_none() {
        return Err(Error::new(
            ErrorCode::EPrinterNotFound,
            format!("no such printer: {}", batch.printer.0),
        ));
    }
    let existing: Option<i64> = tx
        .query_row("SELECT 1 FROM batches WHERE id = ?1", [id], |r| r.get(0))
        .optional()
        .map_err(sql)?;
    if existing.is_some() {
        return Err(state_error("a batch with this id already exists"));
    }
    if let Some(key) = &batch.idempotency_key {
        let taken: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM batches WHERE idempotency_key = ?1",
                [key],
                |r| r.get(0),
            )
            .optional()
            .map_err(sql)?;
        if taken.is_some() {
            return Err(Error::new(
                ErrorCode::EBatchIdempotencyConflict,
                "the idempotency key already belongs to a batch",
            ));
        }
    }
    let stamp = now();
    tx.execute(
        "INSERT INTO batches (id, title, kind, template_id, printer_id, state, pause_reason,
                              chunk_size, copies, render_time, options_json, template_sha256,
                              idempotency_key, row_total, label_total, source_sha256,
                              mapping_sha256, records_sha256, resumable, contains_secrets,
                              queue_seq, error_code, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17,
                 ?18, ?19, ?20, ?21, NULL, ?22, ?22)",
        rusqlite::params![
            id,
            batch.title,
            batch.kind.as_str(),
            batch.template_id,
            batch.printer.0,
            batch.state.as_str(),
            batch.pause_reason,
            batch.chunk_size,
            batch.copies,
            batch.render_time.unix_timestamp(),
            batch.options_json,
            template_sha256,
            batch.idempotency_key,
            rows.len() as i64,
            batch.label_total as i64,
            batch.source_sha256,
            batch.mapping_sha256,
            records_sha256,
            batch.resumable as i64,
            batch.contains_secrets as i64,
            batch.queue_seq,
            stamp,
        ],
    )
    .map_err(sql)?;
    {
        let mut stmt = tx
            .prepare(
                "INSERT INTO batch_rows (batch_id, row_index, chunk_no, state, job_id, error_code,
                                         skip_reason, source_line, issue_kind, attempts, member,
                                         group_no)
                 VALUES (?1, ?2, NULL, ?3, NULL, ?4, ?5, ?6, ?7, 0, ?8, ?9)",
            )
            .map_err(sql)?;
        for row in rows {
            stmt.execute(rusqlite::params![
                id,
                row.row_no,
                row.state.as_str(),
                code_text(row.error_code),
                row.skip_reason,
                row.source_line.map(|n| n as i64),
                row.issue_kind,
                row.member,
                row.group_no,
            ])
            .map_err(sql)?;
        }
    }
    // A crash here rolls the whole create back; its files are swept at startup.
    crate::batch_log::crash_point("batch-create-before-commit");
    tx.commit().map_err(sql)
}

pub(crate) fn set_state(
    c: &Connection,
    id: &str,
    state: BatchState,
    pause_reason: Option<&str>,
    error_code: Option<ErrorCode>,
) -> Result<(), Error> {
    let n = c
        .execute(
            "UPDATE batches SET state = ?2, pause_reason = ?3, error_code = ?4, updated_at = ?5
             WHERE id = ?1",
            rusqlite::params![
                id,
                state.as_str(),
                pause_reason,
                code_text(error_code),
                now()
            ],
        )
        .map_err(sql)?;
    if n == 0 {
        return Err(not_found(id));
    }
    Ok(())
}

pub(crate) fn set_queue_seq(c: &Connection, id: &str, seq: Option<i64>) -> Result<(), Error> {
    let n = c
        .execute(
            "UPDATE batches SET queue_seq = ?2, updated_at = ?3 WHERE id = ?1",
            rusqlite::params![id, seq, now()],
        )
        .map_err(sql)?;
    if n == 0 {
        return Err(not_found(id));
    }
    Ok(())
}

fn row_state(c: &Connection, id: &str, row_no: u32) -> Result<RowState, Error> {
    let text: Option<String> = c
        .query_row(
            "SELECT state FROM batch_rows WHERE batch_id = ?1 AND row_index = ?2",
            rusqlite::params![id, row_no],
            |r| r.get(0),
        )
        .optional()
        .map_err(sql)?;
    let text = text.ok_or_else(|| state_error(format!("batch has no row {row_no}")))?;
    RowState::parse(&text)
        .ok_or_else(|| crate::error::journal(format!("row {row_no} has an unknown state")))
}

pub(crate) fn queue_chunk(
    c: &Connection,
    id: &str,
    chunk_no: u32,
    row_nos: &[u32],
) -> Result<(), Error> {
    let tx = c.unchecked_transaction().map_err(sql)?;
    batch_exists(&tx, id)?;
    // A chunk number is issued once, ever: it must be above the batch's
    // high-water mark (which survives rows moving to a later chunk) and no job
    // may already carry it as its origin.
    let (last, kind): (i64, String) = tx
        .query_row(
            "SELECT last_chunk, kind FROM batches WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(sql)?;
    let has_job: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM jobs WHERE origin_batch = ?1 AND origin_chunk = ?2",
            rusqlite::params![id, chunk_no],
            |r| r.get(0),
        )
        .map_err(sql)?;
    // A pack run sends the chunks of its printers independently, so its chunks are not
    // recorded in number order: a number below the mark is still unissued when no job and no
    // row carries it (a retry's numbers are always above the mark).
    let carried: i64 = tx
        .query_row(
            "SELECT COUNT(*) FROM batch_rows WHERE batch_id = ?1 AND chunk_no = ?2",
            rusqlite::params![id, chunk_no],
            |r| r.get(0),
        )
        .map_err(sql)?;
    let unissued_below_mark = kind == "pack" && carried == 0;
    if (i64::from(chunk_no) <= last && !unissued_below_mark) || has_job != 0 {
        return Err(state_error(format!(
            "chunk {chunk_no} was already issued; chunk numbers are never reused"
        )));
    }
    let mut seen = std::collections::HashSet::with_capacity(row_nos.len());
    for &row_no in row_nos {
        if !seen.insert(row_no) {
            return Err(state_error(format!(
                "row {row_no} appears twice in a chunk"
            )));
        }
        match row_state(&tx, id, row_no)? {
            RowState::Pending | RowState::Failed | RowState::Interrupted => {}
            other => {
                return Err(state_error(format!(
                    "row {row_no} is {} and cannot be queued",
                    other.as_str()
                )));
            }
        }
        tx.execute(
            "UPDATE batch_rows SET state = 'queued', chunk_no = ?3, job_id = NULL,
                                   error_code = NULL
             WHERE batch_id = ?1 AND row_index = ?2",
            rusqlite::params![id, row_no, chunk_no],
        )
        .map_err(sql)?;
    }
    tx.execute(
        "UPDATE batches SET last_chunk = MAX(last_chunk, ?2) WHERE id = ?1",
        rusqlite::params![id, chunk_no],
    )
    .map_err(sql)?;
    touch(&tx, id)?;
    tx.commit().map_err(sql)
}

pub(crate) fn attach_job(
    c: &Connection,
    id: &str,
    chunk_no: u32,
    job: &JobId,
) -> Result<(), Error> {
    let tx = c.unchecked_transaction().map_err(sql)?;
    let batch_printer: Option<String> = tx
        .query_row("SELECT printer_id FROM batches WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .optional()
        .map_err(sql)?;
    let batch_printer = batch_printer.ok_or_else(|| not_found(id))?;
    // A pack run uses several printers (one per role); its row names the first. The job's
    // printer is then any printer of the run, which the batch layer chose.
    let kind: String = tx
        .query_row("SELECT kind FROM batches WHERE id = ?1", [id], |r| r.get(0))
        .map_err(sql)?;
    let origin: Option<(Option<String>, Option<i64>, String)> = tx
        .query_row(
            "SELECT origin_batch, origin_chunk, printer_id FROM jobs WHERE id = ?1",
            [job.0.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .map_err(sql)?;
    let Some((origin_batch, origin_chunk, job_printer)) = origin else {
        return Err(Error::new(
            ErrorCode::EJobNotFound,
            format!("no such job: {}", job.0),
        ));
    };
    if origin_batch.as_deref() != Some(id) || origin_chunk != Some(i64::from(chunk_no)) {
        return Err(state_error("the job's origin is not this batch and chunk"));
    }
    if kind != "pack" && job_printer != batch_printer {
        return Err(state_error(
            "the job runs on another printer than the batch",
        ));
    }
    let (rows, other): (i64, i64) = tx
        .query_row(
            "SELECT COUNT(*), COALESCE(SUM(job_id IS NOT NULL AND job_id != ?3), 0)
             FROM batch_rows WHERE batch_id = ?1 AND chunk_no = ?2",
            rusqlite::params![id, chunk_no, job.0.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .map_err(sql)?;
    if rows == 0 {
        return Err(state_error(format!(
            "no rows are recorded for chunk {chunk_no}"
        )));
    }
    if other != 0 {
        return Err(state_error(format!(
            "chunk {chunk_no} already has another job; a chunk takes one job"
        )));
    }
    tx.execute(
        "UPDATE batch_rows SET job_id = ?3 WHERE batch_id = ?1 AND chunk_no = ?2
         AND job_id IS NULL",
        rusqlite::params![id, chunk_no, job.0.to_string()],
    )
    .map_err(sql)?;
    touch(&tx, id)?;
    tx.commit().map_err(sql)
}

pub(crate) fn job_for_chunk(
    c: &Connection,
    id: &str,
    chunk_no: u32,
) -> Result<Option<JobId>, Error> {
    let mut stmt = c
        .prepare(
            "SELECT id FROM jobs WHERE origin_batch = ?1 AND origin_chunk = ?2
             ORDER BY rowid LIMIT 2",
        )
        .map_err(sql)?;
    let mut found = stmt
        .query_map(rusqlite::params![id, chunk_no], |r| r.get::<_, String>(0))
        .map_err(sql)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(sql)?;
    // Two jobs for one chunk is exactly the double print this lookup exists to
    // prevent: never pick one of them.
    if found.len() > 1 {
        return Err(state_error(format!(
            "more than one job carries chunk {chunk_no}"
        )));
    }
    let text = found.pop();
    text.map(|t| {
        t.parse::<ulid::Ulid>()
            .map(JobId)
            .map_err(|e| crate::error::journal(format!("bad job id in journal: {e}")))
    })
    .transpose()
}

pub(crate) fn mark_rows(c: &Connection, id: &str, updates: &[RowUpdate]) -> Result<(), Error> {
    let tx = c.unchecked_transaction().map_err(sql)?;
    batch_exists(&tx, id)?;
    for u in updates {
        let old = row_state(&tx, id, u.row_no)?;
        let frozen = matches!(old, RowState::Printed | RowState::Skipped);
        if frozen && old != u.state {
            return Err(state_error(format!(
                "row {} is {} and never changes state",
                u.row_no,
                old.as_str()
            )));
        }
        // BAT-03: a row reaches Printed only from Queued, Printing or Interrupted.
        if u.state == RowState::Printed
            && !matches!(
                old,
                RowState::Queued | RowState::Printing | RowState::Interrupted | RowState::Printed
            )
        {
            return Err(state_error(format!(
                "row {} is {} and cannot become printed",
                u.row_no,
                old.as_str()
            )));
        }
        if frozen {
            // Re-marking the same final state changes nothing, not even its codes.
            continue;
        }
        tx.execute(
            "UPDATE batch_rows SET state = ?3, error_code = ?4, skip_reason = ?5,
                                   attempts = COALESCE(?6, attempts)
             WHERE batch_id = ?1 AND row_index = ?2",
            rusqlite::params![
                id,
                u.row_no,
                u.state.as_str(),
                code_text(u.error_code),
                u.skip_reason,
                u.attempts,
            ],
        )
        .map_err(sql)?;
    }
    touch(&tx, id)?;
    // A crash here rolls the whole call back: SQLite never saw the commit.
    crate::batch_log::crash_point("batch-mark-before-commit");
    tx.commit().map_err(sql)
}

fn row_from_row(r: &Row) -> Result<BatchRowRecord, rusqlite::Error> {
    let state: String = r.get(2)?;
    Ok(BatchRowRecord {
        row_no: r.get(0)?,
        chunk_no: r.get(1)?,
        state: RowState::parse(&state)
            .ok_or_else(|| bad_row(2, format!("unknown row state {state}")))?,
        job: parse_job(3, r.get(3)?)?,
        error_code: parse_code(4, r.get(4)?)?,
        skip_reason: r.get(5)?,
        source_line: r.get::<_, Option<i64>>(6)?.map(|n| n as u64),
        issue_kind: r.get(7)?,
        attempts: r.get(8)?,
        member: r.get(9)?,
        group_no: r.get(10)?,
    })
}

pub(crate) fn rows(
    c: &Connection,
    id: &str,
    filter: &RowFilter,
) -> Result<Vec<BatchRowRecord>, Error> {
    batch_exists(c, id)?;
    let mut query = String::from(
        "SELECT row_index, chunk_no, state, job_id, error_code, skip_reason, source_line,
                issue_kind, attempts, member, group_no
         FROM batch_rows WHERE batch_id = ?1 AND row_index >= ?2",
    );
    if !filter.states.is_empty() {
        let list = filter
            .states
            .iter()
            .map(|s| format!("'{}'", s.as_str()))
            .collect::<Vec<_>>()
            .join(",");
        query.push_str(&format!(" AND state IN ({list})"));
    }
    query.push_str(" ORDER BY row_index LIMIT ?3");
    let mut stmt = c.prepare(&query).map_err(sql)?;
    let found = stmt
        .query_map(
            rusqlite::params![id, filter.from_row.unwrap_or(0), filter.limit],
            row_from_row,
        )
        .map_err(sql)?;
    found.collect::<Result<Vec<_>, _>>().map_err(sql)
}

fn counts(c: &Connection, id: &str) -> Result<RowCounts, Error> {
    let mut stmt = c
        .prepare("SELECT state, COUNT(*) FROM batch_rows WHERE batch_id = ?1 GROUP BY state")
        .map_err(sql)?;
    let found = stmt
        .query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, u32>(1)?)))
        .map_err(sql)?;
    let mut out = RowCounts::default();
    for item in found {
        let (state, n) = item.map_err(sql)?;
        match RowState::parse(&state) {
            Some(RowState::Pending) => out.pending = n,
            Some(RowState::Queued) => out.queued = n,
            Some(RowState::Printing) => out.printing = n,
            Some(RowState::Printed) => out.printed = n,
            Some(RowState::Failed) => out.failed = n,
            Some(RowState::Skipped) => out.skipped = n,
            Some(RowState::Interrupted) => out.interrupted = n,
            _ => return Err(crate::error::journal("a row has an unknown state")),
        }
    }
    Ok(out)
}

fn batch_from_row(r: &Row) -> Result<BatchRecord, rusqlite::Error> {
    let kind: String = r.get(2)?;
    let state: String = r.get(5)?;
    Ok(BatchRecord {
        id: r.get(0)?,
        title: r.get(1)?,
        kind: BatchKind::parse(&kind)
            .ok_or_else(|| bad_row(2, format!("unknown batch kind {kind}")))?,
        template_id: r.get(3)?,
        printer: PrinterId(r.get(4)?),
        state: BatchState::parse(&state)
            .ok_or_else(|| bad_row(5, format!("unknown batch state {state}")))?,
        pause_reason: r.get(6)?,
        chunk_size: r.get(7)?,
        copies: r.get(8)?,
        render_time: get_time(r, 9)?,
        options_json: r.get(10)?,
        template_sha256: r.get(11)?,
        idempotency_key: r.get(12)?,
        row_total: r.get(13)?,
        label_total: r.get::<_, i64>(14)? as u64,
        source_sha256: r.get(15)?,
        mapping_sha256: r.get(16)?,
        records_sha256: r.get(17)?,
        resumable: r.get::<_, i64>(18)? != 0,
        contains_secrets: r.get::<_, i64>(19)? != 0,
        queue_seq: r.get(20)?,
        error_code: parse_code(21, r.get(21)?)?,
        created: get_time(r, 22)?,
        updated: get_time(r, 23)?,
        last_chunk: r.get(24)?,
        counts: RowCounts::default(),
    })
}

fn with_counts(c: &Connection, mut batch: BatchRecord) -> Result<BatchRecord, Error> {
    batch.counts = counts(c, &batch.id)?;
    Ok(batch)
}

pub(crate) fn info(c: &Connection, id: &str) -> Result<BatchRecord, Error> {
    let batch = c
        .query_row(
            &format!("SELECT {BATCH_COLS} FROM batches WHERE id = ?1"),
            [id],
            batch_from_row,
        )
        .optional()
        .map_err(sql)?
        .ok_or_else(|| not_found(id))?;
    with_counts(c, batch)
}

pub(crate) fn find_by_key(c: &Connection, key: &str) -> Result<Option<BatchRecord>, Error> {
    let batch = c
        .query_row(
            &format!("SELECT {BATCH_COLS} FROM batches WHERE idempotency_key = ?1"),
            [key],
            batch_from_row,
        )
        .optional()
        .map_err(sql)?;
    batch.map(|b| with_counts(c, b)).transpose()
}

pub(crate) fn load_unfinished(c: &Connection) -> Result<Vec<BatchRecord>, Error> {
    let mut stmt = c
        .prepare(&format!(
            "SELECT {BATCH_COLS} FROM batches
             WHERE state IN ('pending', 'running', 'paused', 'canceling')
             ORDER BY created_at, id"
        ))
        .map_err(sql)?;
    let found = stmt.query_map([], batch_from_row).map_err(sql)?;
    let batches = found.collect::<Result<Vec<_>, _>>().map_err(sql)?;
    batches.into_iter().map(|b| with_counts(c, b)).collect()
}

pub(crate) fn all_ids(c: &Connection) -> Result<Vec<String>, Error> {
    let mut stmt = c.prepare("SELECT id FROM batches").map_err(sql)?;
    let found = stmt.query_map([], |r| r.get::<_, String>(0)).map_err(sql)?;
    found.collect::<Result<Vec<_>, _>>().map_err(sql)
}

const TERMINAL: &str = "('canceled', 'completed', 'completed_with_failures', 'failed')";

pub(crate) fn delete_terminal(c: &Connection, id: &str) -> Result<(), Error> {
    let tx = c.unchecked_transaction().map_err(sql)?;
    let state: Option<String> = tx
        .query_row("SELECT state FROM batches WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .optional()
        .map_err(sql)?;
    let state = state.ok_or_else(|| not_found(id))?;
    if !BatchState::parse(&state).is_some_and(BatchState::is_terminal) {
        return Err(state_error(format!(
            "batch is {state}; only a terminal batch can be deleted"
        )));
    }
    tx.execute("DELETE FROM batches WHERE id = ?1", [id])
        .map_err(sql)?;
    tx.commit().map_err(sql)
}

/// Delete terminal batches last changed before `cutoff` (Unix seconds) and
/// return their ids so the caller removes their spool directories.
pub(crate) fn delete_terminal_before(c: &Connection, cutoff: i64) -> Result<Vec<String>, Error> {
    let tx = c.unchecked_transaction().map_err(sql)?;
    let ids = {
        let mut stmt = tx
            .prepare(&format!(
                "SELECT id FROM batches WHERE state IN {TERMINAL} AND updated_at < ?1"
            ))
            .map_err(sql)?;
        let found = stmt
            .query_map([cutoff], |r| r.get::<_, String>(0))
            .map_err(sql)?;
        found.collect::<Result<Vec<_>, _>>().map_err(sql)?
    };
    for id in &ids {
        tx.execute("DELETE FROM batches WHERE id = ?1", [id])
            .map_err(sql)?;
    }
    tx.commit().map_err(sql)?;
    Ok(ids)
}

/// Delete every batch of a printer (used when the printer is forgotten) and
/// return the ids so the caller removes their spool directories. The caller
/// holds the transaction.
pub(crate) fn delete_for_printer(c: &Connection, printer: &str) -> Result<Vec<String>, Error> {
    let ids = {
        let mut stmt = c
            .prepare("SELECT id FROM batches WHERE printer_id = ?1")
            .map_err(sql)?;
        let found = stmt
            .query_map([printer], |r| r.get::<_, String>(0))
            .map_err(sql)?;
        found.collect::<Result<Vec<_>, _>>().map_err(sql)?
    };
    c.execute("DELETE FROM batches WHERE printer_id = ?1", [printer])
        .map_err(sql)?;
    Ok(ids)
}
