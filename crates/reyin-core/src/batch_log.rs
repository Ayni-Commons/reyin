//! The batch log: a narrow, template-agnostic API over the batch tables of the
//! core journal (schema v4) and the batch spool directories.
//!
//! A batch is a group of ordinary core jobs ("chunks"); this module stores
//! what the batch layer above needs to survive a crash: the batch row, one row
//! record per source row, the canonical template snapshot and the validated
//! records file. Core never imports batch types and never interprets records:
//! the records and the template are opaque, hashed byte blobs; row states are
//! the closed vocabulary of the batch specification and are stored as text.
//!
//! Rules enforced here, which stop a bug in the layer above from printing a
//! label twice through the journal (core does not check that a row marked
//! `Printed` was confirmed by its job: BAT-04 makes the job the source of
//! truth, and that reading is the batch layer's):
//!
//! * **Files before row.** [`BatchLog::create`] writes the template snapshot and
//!   the records file (temporary file, fsync, atomic rename) and only then
//!   commits the batch row and its row records in one transaction. A crash in
//!   between leaves a spool directory without a row; startup removes it. A row
//!   whose file is missing or whose SHA-256 differs is `E_JOURNAL` when read.
//! * **Printed and skipped rows never move.** No call changes the state of a
//!   row that is `Printed` or `Skipped` (spec BAT-03).
//! * **Chunk numbers are issued once.** `queue_chunk` needs a number above the
//!   batch's high-water mark and refuses one any job already carries; the
//!   mark survives rows moving to a later chunk.
//! * **One job per chunk.** [`BatchLog::attach_job`] records a job id on a chunk's
//!   rows only when the job's journaled origin is exactly that `(batch, chunk)`
//!   and no other job is attached to the chunk.
//! * **No values.** Rows hold indexes, states, codes, job ids and counts. Record
//!   values exist only in the hashed records file (BAT-55). Core checks the
//!   length and control characters of free text (titles, reasons, options) but
//!   cannot know whether it holds a value: keeping values out is the batch
//!   layer's duty.
//!
//! `BatchLog` writes through the journal thread and bypasses the printer
//! actors; it takes part in the same SQLite file, durability setting
//! (`synchronous = FULL`) and transactions as job state. Core recovery does not
//! read these tables (spec CORE-7).

use std::time::Duration;

use bytes::Bytes;
use sha2::{Digest as _, Sha256};
use time::OffsetDateTime;

use reyin_model::ids::{JobId, PrinterId};
use reyin_model::{Error, ErrorCode};

use crate::journal::batches;

/// Most rows one batch may hold (`Table::MAX_ROWS`, spec BAT-34).
pub const MAX_BATCH_ROWS: usize = 100_000;
/// Most labels one batch may hold (`rows x copies`, spec BAT-34).
pub const MAX_BATCH_LABELS: u64 = 1_000_000;
/// Most rows one `queue_chunk`, `mark_rows` or `rows` call may touch.
pub const MAX_ROWS_PER_CALL: usize = 1000;
/// Largest stored records file (spec BAT-34).
pub const MAX_RECORDS_BYTES: usize = 64 * 1024 * 1024;
/// Largest template snapshot: the core input limit (spec BAT-50).
pub const MAX_TEMPLATE_BYTES: usize = 8 * 1024 * 1024;
/// Largest `options_json`.
pub const MAX_OPTIONS_BYTES: usize = 64 * 1024;
/// A spool directory younger than this is never removed by [`BatchLog::sweep_orphans`]
/// or [`BatchLog::prune`]: it may belong to a `create` that has not committed.
pub const ORPHAN_GRACE: Duration = Duration::from_secs(60 * 60);

pub(crate) const TEMPLATE_FILE: &str = "template.json";
pub(crate) const RECORDS_FILE: &str = "records.jsonl";

macro_rules! text_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident => $text:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
        #[non_exhaustive]
        pub enum $name {
            $($(#[$vmeta])* $variant),+
        }

        impl $name {
            /// The text stored in the journal.
            pub const fn as_str(self) -> &'static str {
                match self { $(Self::$variant => $text),+ }
            }

            /// Parse the stored text.
            pub fn parse(text: &str) -> Option<Self> {
                match text { $($text => Some(Self::$variant),)+ _ => None }
            }
        }
    };
}

text_enum! {
    /// The state of a batch (spec C2, table "Batch states").
    BatchState {
        /// Persisted, nothing submitted yet.
        Pending => "pending",
        /// Chunks are being submitted or printed.
        Running => "running",
        /// Paused; the reason is stored beside it.
        Paused => "paused",
        /// Cancel requested, running jobs are being canceled.
        Canceling => "canceling",
        /// Canceled. Terminal.
        Canceled => "canceled",
        /// Every row printed or skipped. Terminal.
        Completed => "completed",
        /// Done with failed or interrupted rows; terminal until retried.
        CompletedWithFailures => "completed_with_failures",
        /// The batch layer failed irrecoverably. Terminal.
        Failed => "failed",
    }
}

impl BatchState {
    /// Terminal states: the batch may be deleted and is pruned after the
    /// retention period. `CompletedWithFailures` counts, it is terminal until
    /// retried.
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Canceled | Self::Completed | Self::CompletedWithFailures | Self::Failed
        )
    }
}

text_enum! {
    /// The state of one row (spec C2, table "Row states"). A skipped row's
    /// reason and a failed row's error code are stored in their own columns.
    RowState {
        /// Valid, not yet in a submitted chunk.
        Pending => "pending",
        /// In a chunk recorded for submission.
        Queued => "queued",
        /// Its chunk's job is processing.
        Printing => "printing",
        /// All labels confirmed. Never changes again.
        Printed => "printed",
        /// The job failed before the row was confirmed.
        Failed => "failed",
        /// Never sent. Never changes again.
        Skipped => "skipped",
        /// Outcome unknown.
        Interrupted => "interrupted",
    }
}

text_enum! {
    /// What a batch row stands for.
    BatchKind {
        /// One template repeated for every source row.
        Batch => "batch",
        /// A label pack run (one row per pack entry).
        Pack => "pack",
    }
}

/// The records file: validated records, one JSON value per line, opaque to
/// core. Its SHA-256 is stored in the batch row.
#[derive(Clone, Debug)]
pub struct RecordsBlob(pub Bytes);

/// The canonical template snapshot (`template.json`), opaque to core and at
/// most [`MAX_TEMPLATE_BYTES`]. Its SHA-256 is stored in the batch row.
#[derive(Clone, Debug)]
pub struct TemplateBlob(pub Bytes);

/// A batch to create.
#[derive(Clone, Debug)]
pub struct NewBatch {
    /// The batch id: a canonical ULID.
    pub id: String,
    /// A title that never contains record values and is not derived from them
    /// (at most 256 bytes).
    pub title: String,
    /// Batch or pack.
    pub kind: BatchKind,
    /// The stored template id, if the template has one.
    pub template_id: Option<String>,
    /// The printer; it must exist.
    pub printer: PrinterId,
    /// The first state: `Pending` or `Running`.
    pub state: BatchState,
    /// Why the batch is paused, if it is (at most 128 bytes, no values).
    pub pause_reason: Option<String>,
    /// Rows per chunk, 1..=1000.
    pub chunk_size: u32,
    /// Copies per row, 1..=1000.
    pub copies: u32,
    /// The pinned render time (spec BAT-35).
    pub render_time: OffsetDateTime,
    /// Print options, title, `reprint_safe` and the pinned time as a JSON
    /// object (at most [`MAX_OPTIONS_BYTES`], no record values).
    pub options_json: String,
    /// The idempotency key: 1..=128 characters of `[A-Za-z0-9._:-]`. At most
    /// one batch holds a given key. It is stored as given: for a batch with
    /// secrets it must not be derived from any record value.
    pub idempotency_key: Option<String>,
    /// Labels in the batch (`rows x copies`), at most [`MAX_BATCH_LABELS`].
    pub label_total: u64,
    /// SHA-256 of the source file, lower-case hex. Must be `None` when
    /// `contains_secrets` is set: a digest of a file with secrets is refused.
    pub source_sha256: Option<String>,
    /// SHA-256 of the mapping, lower-case hex.
    pub mapping_sha256: Option<String>,
    /// Whether the batch can resume after a restart. Requires a records file.
    pub resumable: bool,
    /// Whether record values are secrets. Then no records file is stored and
    /// the batch is not resumable (spec BAT-52).
    pub contains_secrets: bool,
    /// Position in the print queue, if queued (label packs, LP-410).
    pub queue_seq: Option<i64>,
}

/// One row of a new batch.
#[derive(Clone, Debug)]
pub struct NewRow {
    /// The source row number, from 1 (`row_no`, RR-01).
    pub row_no: u32,
    /// The first state: `Pending`, or `Skipped` for a row never sent.
    pub state: RowState,
    /// The code of an invalid row.
    pub error_code: Option<ErrorCode>,
    /// Why the row is skipped (at most 128 bytes, no values).
    pub skip_reason: Option<String>,
    /// The physical line for display.
    pub source_line: Option<u64>,
    /// The kind of the row's issue, value-free (at most 64 bytes).
    pub issue_kind: Option<String>,
    /// Label packs: the pack member.
    pub member: Option<u32>,
    /// Label packs: the group number.
    pub group_no: Option<u32>,
}

/// A change to one row for [`BatchLog::mark_rows`].
#[derive(Clone, Debug)]
pub struct RowUpdate {
    /// The source row number.
    pub row_no: u32,
    /// The new state.
    pub state: RowState,
    /// Replaces the stored error code (`None` clears it).
    pub error_code: Option<ErrorCode>,
    /// Replaces the stored skip reason (`None` clears it).
    pub skip_reason: Option<String>,
    /// Replaces the attempt count when set.
    pub attempts: Option<u32>,
}

/// Which rows [`BatchLog::rows`] returns.
#[derive(Clone, Debug)]
pub struct RowFilter {
    /// Only these states (empty: all).
    pub states: Vec<RowState>,
    /// Only rows from this `row_no` on, inclusive.
    pub from_row: Option<u32>,
    /// At most this many rows, 1..=1000.
    pub limit: u32,
}

impl Default for RowFilter {
    fn default() -> Self {
        Self {
            states: Vec::new(),
            from_row: None,
            limit: 100,
        }
    }
}

/// Row counts by state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct RowCounts {
    /// Rows in `Pending`.
    pub pending: u32,
    /// Rows in `Queued`.
    pub queued: u32,
    /// Rows in `Printing`.
    pub printing: u32,
    /// Rows in `Printed`.
    pub printed: u32,
    /// Rows in `Failed`.
    pub failed: u32,
    /// Rows in `Skipped`.
    pub skipped: u32,
    /// Rows in `Interrupted`.
    pub interrupted: u32,
}

/// A stored batch.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct BatchRecord {
    /// The batch id.
    pub id: String,
    /// The title.
    pub title: String,
    /// Batch or pack.
    pub kind: BatchKind,
    /// The stored template id.
    pub template_id: Option<String>,
    /// The printer.
    pub printer: PrinterId,
    /// The state.
    pub state: BatchState,
    /// Why the batch is paused.
    pub pause_reason: Option<String>,
    /// Rows per chunk.
    pub chunk_size: u32,
    /// Copies per row.
    pub copies: u32,
    /// The pinned render time.
    pub render_time: OffsetDateTime,
    /// The stored options.
    pub options_json: String,
    /// SHA-256 of the template snapshot, computed by core at create.
    pub template_sha256: String,
    /// The idempotency key.
    pub idempotency_key: Option<String>,
    /// Rows in the batch.
    pub row_total: u32,
    /// Labels in the batch.
    pub label_total: u64,
    /// SHA-256 of the source file.
    pub source_sha256: Option<String>,
    /// SHA-256 of the mapping.
    pub mapping_sha256: Option<String>,
    /// SHA-256 of the records file, computed by core at create; `None` when no
    /// records file is stored.
    pub records_sha256: Option<String>,
    /// Whether the batch can resume after a restart.
    pub resumable: bool,
    /// Whether record values are secrets.
    pub contains_secrets: bool,
    /// Position in the print queue.
    pub queue_seq: Option<i64>,
    /// The highest chunk number issued so far (0 before the first). The next
    /// chunk is `last_chunk + 1`; numbers are never reissued.
    pub last_chunk: u32,
    /// The code the batch failed with.
    pub error_code: Option<ErrorCode>,
    /// Creation time.
    pub created: OffsetDateTime,
    /// Last change.
    pub updated: OffsetDateTime,
    /// Rows by state.
    pub counts: RowCounts,
}

/// A stored row.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct BatchRowRecord {
    /// The source row number (`row_no`).
    pub row_no: u32,
    /// The chunk the row is in, once queued.
    pub chunk_no: Option<u32>,
    /// The state.
    pub state: RowState,
    /// The job that carries the row's chunk, once attached.
    pub job: Option<JobId>,
    /// The failure or invalid-row code.
    pub error_code: Option<ErrorCode>,
    /// Why the row was skipped.
    pub skip_reason: Option<String>,
    /// The physical line for display.
    pub source_line: Option<u64>,
    /// The kind of the row's issue.
    pub issue_kind: Option<String>,
    /// How many times the row was sent.
    pub attempts: u32,
    /// Label packs: the pack member.
    pub member: Option<u32>,
    /// Label packs: the group number.
    pub group_no: Option<u32>,
}

/// A handle to the batch log; cheap to clone. Get it from
/// [`crate::Manager::batch_log`].
#[derive(Clone)]
pub struct BatchLog {
    pub(crate) inner: std::sync::Arc<crate::manager::Inner>,
}

impl std::fmt::Debug for BatchLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BatchLog")
    }
}

fn arg(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::EUnsupportedOption, message)
}

fn state_error(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::EBatchState, message)
}

/// A canonical (upper-case) ULID; the id also names the spool directory, so
/// nothing but a ULID ever reaches a path.
pub(crate) fn canonical_id(id: &str) -> Result<String, Error> {
    id.parse::<ulid::Ulid>()
        .map(|u| u.to_string())
        .map_err(|_| arg("the batch id must be a ULID"))
}

fn token(field: &str, value: &str, max: usize) -> Result<(), Error> {
    if value.len() > max {
        return Err(arg(format!("{field} is longer than {max} bytes")));
    }
    if value.chars().any(char::is_control) {
        return Err(arg(format!("{field} contains a control character")));
    }
    Ok(())
}

fn hex_digest(field: &str, value: &Option<String>) -> Result<(), Error> {
    if let Some(v) = value
        && (v.len() != 64 || !v.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
    {
        return Err(arg(format!("{field} must be 64 lower-case hex characters")));
    }
    Ok(())
}

fn sha256_hex(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

fn validate_new(
    batch: &NewBatch,
    rows: &[NewRow],
    records: Option<&RecordsBlob>,
    template: &TemplateBlob,
) -> Result<String, Error> {
    let id = canonical_id(&batch.id)?;
    token("title", &batch.title, 256)?;
    if let Some(t) = &batch.template_id {
        token("template_id", t, 128)?;
    }
    if let Some(r) = &batch.pause_reason {
        token("pause_reason", r, 128)?;
    }
    if !matches!(batch.state, BatchState::Pending | BatchState::Running) {
        return Err(arg("a new batch starts Pending or Running"));
    }
    if !(1..=1000).contains(&batch.chunk_size) || !(1..=1000).contains(&batch.copies) {
        return Err(arg("chunk_size and copies must be 1..=1000"));
    }
    if let Some(key) = &batch.idempotency_key
        && (key.is_empty()
            || key.len() > 128
            || !key
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-')))
    {
        return Err(arg(
            "the idempotency key must be 1..=128 characters of [A-Za-z0-9._:-]",
        ));
    }
    if batch.options_json.len() > MAX_OPTIONS_BYTES {
        return Err(Error::new(
            ErrorCode::EDocumentTooLarge,
            "options_json is too large",
        ));
    }
    if !serde_json::from_str::<serde_json::Value>(&batch.options_json).is_ok_and(|v| v.is_object())
    {
        return Err(arg("options_json must be a JSON object"));
    }
    hex_digest("source_sha256", &batch.source_sha256)?;
    hex_digest("mapping_sha256", &batch.mapping_sha256)?;
    if rows.is_empty() || rows.len() > MAX_BATCH_ROWS {
        return Err(Error::new(
            ErrorCode::EDocumentTooLarge,
            format!("a batch has 1..={MAX_BATCH_ROWS} rows"),
        ));
    }
    if batch.label_total > MAX_BATCH_LABELS {
        return Err(Error::new(
            ErrorCode::EDocumentTooLarge,
            format!("a batch has at most {MAX_BATCH_LABELS} labels"),
        ));
    }
    if template.0.is_empty() || template.0.len() > MAX_TEMPLATE_BYTES {
        return Err(Error::new(
            ErrorCode::EDocumentTooLarge,
            "the template snapshot must be 1 byte to 8 MiB",
        ));
    }
    if let Some(r) = records
        && r.0.len() > MAX_RECORDS_BYTES
    {
        return Err(Error::new(
            ErrorCode::EDocumentTooLarge,
            "the records file is larger than 64 MiB",
        ));
    }
    // A digest of a data file that holds secret values would let anyone with the
    // data directory confirm a guess offline (CORE-S1, LP-822).
    if batch.contains_secrets && batch.source_sha256.is_some() {
        return Err(arg(
            "a batch with secrets stores no digest of its source data",
        ));
    }
    // Secrets never reach the disk; a resumable batch needs its records.
    if batch.contains_secrets && (records.is_some() || batch.resumable) {
        return Err(arg(
            "a batch with secrets stores no records and is not resumable",
        ));
    }
    if batch.resumable != records.is_some() {
        return Err(arg(
            "the records file is stored exactly when the batch is resumable",
        ));
    }
    let mut seen = std::collections::HashSet::with_capacity(rows.len());
    for row in rows {
        if row.row_no == 0 {
            return Err(arg("row numbers start at 1"));
        }
        if !seen.insert(row.row_no) {
            return Err(arg("row numbers must be unique"));
        }
        if !matches!(row.state, RowState::Pending | RowState::Skipped) {
            return Err(arg("a new row is Pending or Skipped"));
        }
        if let Some(r) = &row.skip_reason {
            token("skip_reason", r, 128)?;
        }
        if let Some(k) = &row.issue_kind {
            token("issue_kind", k, 64)?;
        }
    }
    Ok(id)
}

/// Why a stored batch file could not be used.
///
/// The batch layer fails a batch only for a proven defect; anything else is tried again
/// at the next start.
#[derive(Debug)]
#[non_exhaustive]
pub enum StoredFileFault {
    /// Proven: the file is missing, is not a regular file, changed while it was opened,
    /// is larger than its limit, or does not match its stored SHA-256. The message holds no
    /// file content.
    Integrity(String),
    /// Not proven: an I/O failure (permissions, descriptors, a failing disk) that a retry
    /// may cure. The error is `E_JOURNAL` with `retryable` set.
    Unavailable(Error),
}

impl StoredFileFault {
    /// The fault as an ordinary core error (`E_JOURNAL`).
    #[must_use]
    pub fn into_error(self) -> Error {
        match self {
            Self::Integrity(message) => crate::error::journal(message),
            Self::Unavailable(e) => e,
        }
    }
}

/// A kill barrier for the crash tests (a no-op outside them).
#[cfg(all(test, feature = "formats"))]
pub(crate) fn crash_point(name: &str) {
    crate::crash_tests::checkpoint(name);
}
/// A kill barrier for the crash tests (a no-op outside them).
#[cfg(not(all(test, feature = "formats")))]
pub(crate) fn crash_point(_name: &str) {}

impl BatchLog {
    /// Create a batch: write `template.json` and `records.jsonl` under
    /// `<data_dir>/spool/batch-<id>/` (temporary file, fsync, rename), then
    /// commit the batch row and all its row records in one transaction. The
    /// hashes are computed here from the blobs.
    ///
    /// Fails with `E_BATCH_IDEMPOTENCY_CONFLICT` when the key is taken (the
    /// caller reads [`BatchLog::find_by_key`] first to return the existing
    /// batch), `E_BATCH_STATE` when the id exists and `E_PRINTER_NOT_FOUND`
    /// when the printer does not. A failed create removes its own directory.
    pub async fn create(
        &self,
        batch: NewBatch,
        rows: Vec<NewRow>,
        records: Option<RecordsBlob>,
        template: TemplateBlob,
    ) -> Result<(), Error> {
        let id = validate_new(&batch, &rows, records.as_ref(), &template)?;
        let shared = &self.inner.shared;
        let template_sha256 = sha256_hex(&template.0);
        let records_sha256 = records.as_ref().map(|r| sha256_hex(&r.0));
        shared.spool.create_batch_dir(&id).await?;
        crash_point("batch-dir-created");
        let written = async {
            shared
                .spool
                .write_batch_file(&id, TEMPLATE_FILE, template.0)
                .await?;
            crash_point("batch-template-written");
            if let Some(records) = records {
                shared
                    .spool
                    .write_batch_file(&id, RECORDS_FILE, records.0)
                    .await?;
            }
            crash_point("batch-files-written");
            let id = id.clone();
            shared
                .journal
                .call(move |c| {
                    batches::insert(
                        c,
                        &id,
                        &batch,
                        &rows,
                        &template_sha256,
                        records_sha256.as_deref(),
                    )
                })
                .await
        }
        .await;
        match written {
            Ok(()) => {
                crash_point("batch-created");
                Ok(())
            }
            Err(e) => {
                // A refused create must not leave its files behind. When the
                // journal thread itself is gone the commit is unknowable, and
                // the files stay for the startup sweep to judge.
                if e.code != ErrorCode::EInternal {
                    shared.spool.remove_batch_dir(&id).await;
                }
                Err(e)
            }
        }
    }

    /// Set a batch's state, pause reason and error code. Durable before it
    /// returns. Core does not enforce the batch state machine (the batch layer
    /// does); it only refuses to touch a batch that does not exist.
    pub async fn set_state(
        &self,
        id: &str,
        state: BatchState,
        pause_reason: Option<String>,
        error_code: Option<ErrorCode>,
    ) -> Result<(), Error> {
        let id = canonical_id(id)?;
        if let Some(r) = &pause_reason {
            token("pause_reason", r, 128)?;
        }
        self.inner
            .shared
            .journal
            .call(move |c| batches::set_state(c, &id, state, pause_reason.as_deref(), error_code))
            .await
    }

    /// Set a batch's position in the print queue.
    pub async fn set_queue_seq(&self, id: &str, seq: Option<i64>) -> Result<(), Error> {
        let id = canonical_id(id)?;
        self.inner
            .shared
            .journal
            .call(move |c| batches::set_queue_seq(c, &id, seq))
            .await
    }

    /// Record a chunk before it is submitted: the rows move to `Queued` with
    /// `chunk_no` and no job. Only `Pending`, `Failed` and `Interrupted` rows
    /// can be queued; a chunk number that already has rows is refused (chunk
    /// numbers are never reused). At most [`MAX_ROWS_PER_CALL`] rows.
    pub async fn queue_chunk(&self, id: &str, chunk_no: u32, row_nos: &[u32]) -> Result<(), Error> {
        let id = canonical_id(id)?;
        if chunk_no == 0 {
            return Err(arg("chunk numbers start at 1"));
        }
        if row_nos.is_empty() || row_nos.len() > MAX_ROWS_PER_CALL {
            return Err(arg(format!("a chunk has 1..={MAX_ROWS_PER_CALL} rows")));
        }
        let row_nos = row_nos.to_vec();
        self.inner
            .shared
            .journal
            .call(move |c| batches::queue_chunk(c, &id, chunk_no, &row_nos))
            .await?;
        crash_point("batch-chunk-queued");
        Ok(())
    }

    /// Record the job id of a submitted chunk on the chunk's rows. The job's
    /// journaled origin must be exactly `Batch { id, chunk_no }`, and a chunk
    /// takes one job only: attaching the same job again is a no-op, attaching
    /// another is refused.
    pub async fn attach_job(&self, id: &str, chunk_no: u32, job: JobId) -> Result<(), Error> {
        let id = canonical_id(id)?;
        self.inner
            .shared
            .journal
            .call(move |c| batches::attach_job(c, &id, chunk_no, &job))
            .await?;
        crash_point("batch-job-attached");
        Ok(())
    }

    /// The job journaled for `(batch, chunk)`, if any: the lookup that makes a
    /// resubmit after a crash safe (spec BAT-51).
    pub async fn job_for_chunk(&self, id: &str, chunk_no: u32) -> Result<Option<JobId>, Error> {
        let id = canonical_id(id)?;
        self.inner
            .shared
            .journal
            .call(move |c| batches::job_for_chunk(c, &id, chunk_no))
            .await
    }

    /// Update up to [`MAX_ROWS_PER_CALL`] rows in one transaction: all or
    /// nothing. A row that is `Printed` or `Skipped` cannot change state.
    pub async fn mark_rows(&self, id: &str, updates: &[RowUpdate]) -> Result<(), Error> {
        let id = canonical_id(id)?;
        if updates.is_empty() || updates.len() > MAX_ROWS_PER_CALL {
            return Err(arg(format!(
                "mark_rows takes 1..={MAX_ROWS_PER_CALL} updates"
            )));
        }
        let mut seen = std::collections::HashSet::with_capacity(updates.len());
        for u in updates {
            if u.row_no == 0 || !seen.insert(u.row_no) {
                return Err(arg("row numbers start at 1 and appear once per call"));
            }
            if let Some(r) = &u.skip_reason {
                token("skip_reason", r, 128)?;
            }
        }
        let updates = updates.to_vec();
        self.inner
            .shared
            .journal
            .call(move |c| batches::mark_rows(c, &id, &updates))
            .await?;
        crash_point("batch-rows-marked");
        Ok(())
    }

    /// Rows of a batch in `row_no` order.
    pub async fn rows(&self, id: &str, filter: RowFilter) -> Result<Vec<BatchRowRecord>, Error> {
        let id = canonical_id(id)?;
        if !(1..=MAX_ROWS_PER_CALL as u32).contains(&filter.limit) {
            return Err(arg(format!("limit must be 1..={MAX_ROWS_PER_CALL}")));
        }
        self.inner
            .shared
            .journal
            .call(move |c| batches::rows(c, &id, &filter))
            .await
    }

    /// One batch with its row counts; `E_BATCH_NOT_FOUND` if absent.
    pub async fn info(&self, id: &str) -> Result<BatchRecord, Error> {
        let id = canonical_id(id)?;
        self.inner
            .shared
            .journal
            .call(move |c| batches::info(c, &id))
            .await
    }

    /// The batch holding an idempotency key, if any.
    pub async fn find_by_key(&self, key: &str) -> Result<Option<BatchRecord>, Error> {
        let key = key.to_owned();
        self.inner
            .shared
            .journal
            .call(move |c| batches::find_by_key(c, &key))
            .await
    }

    /// Every batch that is not in a terminal state (`Pending`, `Running`,
    /// `Paused`, `Canceling`), oldest first: the input of batch recovery.
    pub async fn load_unfinished(&self) -> Result<Vec<BatchRecord>, Error> {
        self.inner
            .shared
            .journal
            .call(batches::load_unfinished)
            .await
    }

    /// The stored records file. Verifies its SHA-256: a missing file or a
    /// mismatch is `E_JOURNAL`; an I/O failure is `E_JOURNAL` with `retryable` set. A
    /// batch without stored records (secrets) is `E_BATCH_STATE`.
    pub async fn read_records(&self, id: &str) -> Result<Bytes, Error> {
        let id = canonical_id(id)?;
        let info = self.info(&id).await?;
        if info.records_sha256.is_none() {
            return Err(state_error("the batch has no stored records"));
        }
        self.read_records_checked(&info)
            .await
            .map_err(StoredFileFault::into_error)
    }

    /// The stored template snapshot, verified against its SHA-256 (a missing
    /// file or a mismatch is `E_JOURNAL`; an I/O failure is `E_JOURNAL` with
    /// `retryable` set).
    pub async fn read_template(&self, id: &str) -> Result<Bytes, Error> {
        let id = canonical_id(id)?;
        let info = self.info(&id).await?;
        self.read_template_checked(&info)
            .await
            .map_err(StoredFileFault::into_error)
    }

    /// As [`BatchLog::read_records`] for a batch row already read, with the kind of failure
    /// told apart: [`StoredFileFault::Integrity`] is proven (missing, altered, not a real
    /// file, too large); [`StoredFileFault::Unavailable`] may pass on a retry. A row without
    /// a stored records hash is an integrity fault.
    pub async fn read_records_checked(&self, rec: &BatchRecord) -> Result<Bytes, StoredFileFault> {
        let id = canonical_id(&rec.id).map_err(StoredFileFault::Unavailable)?;
        let Some(expected) = &rec.records_sha256 else {
            return Err(StoredFileFault::Integrity(
                "the batch has no stored records".into(),
            ));
        };
        self.read_verified(&id, RECORDS_FILE, MAX_RECORDS_BYTES, expected)
            .await
    }

    /// As [`BatchLog::read_template`] for a batch row already read; see
    /// [`BatchLog::read_records_checked`].
    pub async fn read_template_checked(&self, rec: &BatchRecord) -> Result<Bytes, StoredFileFault> {
        let id = canonical_id(&rec.id).map_err(StoredFileFault::Unavailable)?;
        self.read_verified(&id, TEMPLATE_FILE, MAX_TEMPLATE_BYTES, &rec.template_sha256)
            .await
    }

    async fn read_verified(
        &self,
        id: &str,
        name: &'static str,
        max: usize,
        expected: &str,
    ) -> Result<Bytes, StoredFileFault> {
        let data = self
            .inner
            .shared
            .spool
            .read_batch_file(id, name, max)
            .await?;
        if sha256_hex(&data) != expected {
            return Err(StoredFileFault::Integrity(format!(
                "batch {name} does not match its stored SHA-256"
            )));
        }
        Ok(Bytes::from(data))
    }

    /// Remove spool directories that have no batch row and are at least
    /// [`ORPHAN_GRACE`] old, so a `create` in flight is never disturbed.
    /// Returns how many were removed. (Startup removes them regardless of age,
    /// before any `create` can run.)
    pub async fn sweep_orphans(&self) -> Result<usize, Error> {
        sweep(&self.inner.shared, Some(ORPHAN_GRACE)).await
    }

    /// Delete a terminal batch, its rows and its spool directory.
    /// `E_BATCH_STATE` for a batch that is not terminal.
    pub async fn delete(&self, id: &str) -> Result<(), Error> {
        let id = canonical_id(id)?;
        let key = id.clone();
        self.inner
            .shared
            .journal
            .call(move |c| batches::delete_terminal(c, &key))
            .await?;
        crash_point("batch-deleted-rows");
        self.inner.shared.spool.remove_batch_dir(&id).await;
        Ok(())
    }

    /// Delete terminal batches last changed before `older_than`, with their
    /// rows and spool directories, then sweep orphan directories (never one
    /// younger than [`ORPHAN_GRACE`]). Returns the number of batches deleted.
    pub async fn prune(&self, older_than: OffsetDateTime) -> Result<usize, Error> {
        prune(&self.inner.shared, older_than).await
    }
}

/// Remove spool directories without a batch row. `grace` skips directories
/// changed more recently than that; `None` (startup) removes them all.
pub(crate) async fn sweep(
    shared: &crate::journal::Shared,
    grace: Option<Duration>,
) -> Result<usize, Error> {
    let dirs = shared.spool.list_batch_dirs().await?;
    if dirs.is_empty() {
        return Ok(0);
    }
    let known: std::collections::HashSet<String> = shared
        .journal
        .call(batches::all_ids)
        .await?
        .into_iter()
        .collect();
    let now = std::time::SystemTime::now();
    let mut removed = 0;
    for (id, changed) in dirs {
        if known.contains(&id) {
            continue;
        }
        if let Some(grace) = grace {
            // A clock that went backwards counts as young: never delete on doubt.
            let age = now.duration_since(changed).unwrap_or(Duration::ZERO);
            if age < grace {
                continue;
            }
        }
        shared.spool.remove_batch_dir(&id).await;
        removed += 1;
    }
    Ok(removed)
}

pub(crate) async fn prune(
    shared: &crate::journal::Shared,
    older_than: OffsetDateTime,
) -> Result<usize, Error> {
    let ids = shared
        .journal
        .call(move |c| batches::delete_terminal_before(c, older_than.unix_timestamp()))
        .await?;
    crash_point("batch-pruned-rows");
    for id in &ids {
        shared.spool.remove_batch_dir(id).await;
    }
    sweep(shared, Some(ORPHAN_GRACE)).await?;
    Ok(ids.len())
}
