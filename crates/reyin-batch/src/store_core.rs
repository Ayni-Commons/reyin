//! [`CoreStore`]: the batch journal over the batch tables of `reyin-core` (feature `core`).
//!
//! It implements [`RunnerStore`] and adds what a service needs around the runner: creating a
//! batch from a plan (idempotent by key, BAT-57), and loading unfinished batches after a
//! restart (BAT-53). Core stores opaque bytes and text states; every value lives only in the
//! records file this module writes (see [`crate::stored`]), never in the journal tables.
//!
//! # Persistence order (BAT-50, RR-03)
//!
//! Core writes the template snapshot and the records file into the batch's private spool
//! directory first (a temporary file, `fsync`, rename, directory sync; directory `0700`, files
//! `0600`, names derived from the batch id only, nothing followed through a link), and commits
//! the batch row and its row records afterwards, in one transaction. A crash leaves one of
//! three things: no trace, a directory without a row (swept at the next start, and by
//! [`CoreStore::sweep_orphans`] once it is an hour old), or the whole batch.
//!
//! # Restart (BAT-53, BAT-54)
//!
//! [`CoreStore::recover`] reads every unfinished batch from its stored snapshot and records,
//! never from the live template. A batch is set to `Failed` with `E_JOURNAL` only for a
//! **proven** defect: a file that is missing, is not a regular file, is too large, does not
//! match the SHA-256 in its row, does not parse, or rows that do not fit the records. It is
//! listed in [`Recovery::failed`]; nothing of it is sent again, its rows keep their last
//! journaled state, and the other batches still recover. Any other error (an I/O failure, a
//! busy journal) proves nothing: the batch is left exactly as it was and listed in
//! [`Recovery::deferred`] to be tried again at the next start. A person looks at a failed
//! batch; there is no automatic repair. A `Failed` batch keeps its idempotency key (a retry
//! with the key returns it, and the caller reads its state), is deleted by retention like any
//! terminal batch, and a deferred batch, not being terminal, is never pruned.
//!
//! # Secret batches (BAT-52)
//!
//! A batch with secrets has no records file, no digest of its data, no plan digest that
//! covers a value (see [`BatchPlan::digest`](crate::BatchPlan::digest)) and `resumable = false`.
//! It never sends its template again, so a damaged snapshot does not fail it: its unfinished
//! rows become `Interrupted`.
//! Its values live only in the [`CoreRunnerHost`](crate::CoreRunnerHost) and the plan, which
//! overwrite them when dropped (best effort: copies made earlier by the allocator or by a
//! caller are out of reach). After a restart its unfinished rows are `Interrupted`; a person
//! must supply the values again to print them.
//!
//! # Retention and deletion
//!
//! Terminal batches and their spool directory are removed after
//! [`BatchConfig::retention`](crate::BatchConfig) (default 7 days) by
//! [`CoreStore::prune_expired`], or at once by [`CoreStore::delete`]. Deletion unlinks the
//! files and the journal runs with SQLite `secure_delete`, but this is not a guaranteed
//! erase: a copy can remain in file system journals, snapshots, backups, wear-levelled flash
//! or a write-ahead log not yet checkpointed. Where that matters, use an encrypted volume.

use std::collections::BTreeMap;
use std::time::Duration;

use bytes::Bytes;
use reyin_core::Manager;
use reyin_core::batch_log::{
    BatchKind, BatchLog, BatchRecord, NewBatch, NewRow, RecordsBlob, RowFilter,
    RowState as CoreRow, RowUpdate as CoreUpdate, TemplateBlob,
};
use reyin_model::ErrorCode;
use reyin_model::ids::JobId;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::planner::{PlannedRow, plan_chunks, record_bytes};
use crate::stored::{
    StoredRecords, encode_records, from_core_row, from_core_state, parse_reason, reason_text,
    to_core_row, to_core_state,
};
use crate::{
    BatchConfig, BatchError, BatchId, BatchPauseReason, BatchPlan, BatchState, Chunk,
    RecoveredBatch, RecoveredChunk, RowState, RowUpdate, RunnerSetup, RunnerStore,
};

/// The values `options_json` keeps. No cell value is in it: a title the caller chose, flags,
/// the job options, and the plan digest.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredOptions {
    title: String,
    reprint_safe: bool,
    untrusted: bool,
    /// `local-file` when a person started the batch from a local file (BAT-78 audit).
    origin: String,
    plan_digest: String,
    options: serde_json::Value,
}

/// What [`CoreStore::start_batch`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Started {
    /// The batch, new or the existing one for the same idempotency key.
    pub id: BatchId,
    /// `false` when the key already named an equal batch and nothing was created.
    pub created: bool,
}

/// A batch read back from the journal for recovery.
#[derive(Debug)]
#[non_exhaustive]
pub struct StoredBatch {
    /// The batch.
    pub id: BatchId,
    /// The settings to recover the runner with.
    pub setup: RunnerSetup,
    /// The journaled state, chunks and rows.
    pub recovered: RecoveredBatch,
}

/// Why one batch could not be loaded.
enum LoadFault {
    /// A proven defect of the stored files or rows: the batch is failed.
    Proven,
    /// An error that proves nothing: the batch is left alone and tried again.
    Other(BatchError),
}

impl LoadFault {
    fn from_file(fault: reyin_core::batch_log::StoredFileFault) -> Self {
        match fault {
            reyin_core::batch_log::StoredFileFault::Integrity(_) => Self::Proven,
            other => Self::Other(core(other.into_error())),
        }
    }
}

/// A batch that could not be recovered and was set to `Failed`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct FailedBatch {
    /// The journal's id of the batch (text, as stored).
    pub id: String,
    /// Always `E_JOURNAL`: the stored files or rows cannot be trusted.
    pub code: ErrorCode,
}

/// A batch recovery could not judge (an I/O or journal error, not a proven defect). It was
/// left unchanged and is tried again at the next start.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct DeferredBatch {
    /// The journal's id of the batch (text, as stored).
    pub id: String,
    /// The code of the error that stopped the read.
    pub code: ErrorCode,
}

/// What [`CoreStore::recover`] found.
#[derive(Debug)]
#[non_exhaustive]
pub struct Recovery {
    /// Batches ready for [`Runner::recover`](crate::Runner::recover).
    pub loaded: Vec<StoredBatch>,
    /// Batches set to `Failed` because their stored files or rows are not trustworthy.
    pub failed: Vec<FailedBatch>,
    /// Batches left unchanged because the read failed for a reason that proves nothing.
    pub deferred: Vec<DeferredBatch>,
    /// Spool directories without a batch row that were removed.
    pub swept_orphans: usize,
}

/// The batch journal over core. Cheap to clone.
#[derive(Clone)]
pub struct CoreStore {
    log: BatchLog,
}

impl std::fmt::Debug for CoreStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CoreStore").finish_non_exhaustive()
    }
}

fn core(e: reyin_model::Error) -> BatchError {
    BatchError::Core(e)
}

impl CoreStore {
    /// The journal of `manager`.
    pub fn new(manager: &Manager) -> Self {
        Self {
            log: manager.batch_log(),
        }
    }

    /// The underlying batch log (for hosts that read rows or delete batches).
    pub fn log(&self) -> &BatchLog {
        &self.log
    }

    /// Persist `plan` as a batch in state `initial` (`Pending` or `Running`) and return it.
    ///
    /// Order: the plan must be startable (BAT-63, BAT-74: nothing is created otherwise); an
    /// existing batch with the same idempotency key and an equal plan digest is returned
    /// (BAT-57); a key with a different digest is `IdempotencyConflict`; otherwise the
    /// template snapshot and records file are written first and the batch row after them
    /// (BAT-50, done by core). A batch with secrets gets no records file and is not
    /// resumable (BAT-52).
    ///
    /// # Errors
    /// `Core` with a blocking finding (`E_UNSUPPORTED_OPTION`), `IdempotencyConflict`,
    /// `InvalidSpec` for an initial state other than `Pending` or `Running`, and journal errors.
    pub async fn start_batch(
        &self,
        plan: &BatchPlan,
        initial: BatchState,
    ) -> Result<Started, BatchError> {
        plan.ensure_startable()?;
        if !matches!(initial, BatchState::Pending | BatchState::Running) {
            return Err(BatchError::InvalidSpec { field: "state" });
        }
        if let Some(key) = plan.idempotency_key()
            && let Some(existing) = self.log.find_by_key(key).await.map_err(core)?
        {
            return self.same_plan(existing, plan);
        }
        let id = BatchId::new();
        let (new, rows, records, template) = self.parts(plan, &id, initial)?;
        match self.log.create(new, rows, records, template).await {
            Ok(()) => Ok(Started { id, created: true }),
            Err(e) => {
                // Two starts with one key can race: the loser finds the winner's batch.
                if let Some(key) = plan.idempotency_key()
                    && let Ok(Some(existing)) = self.log.find_by_key(key).await
                {
                    return self.same_plan(existing, plan);
                }
                Err(core(e))
            }
        }
    }

    fn same_plan(&self, existing: BatchRecord, plan: &BatchPlan) -> Result<Started, BatchError> {
        let stored: Option<StoredOptions> = serde_json::from_str(&existing.options_json).ok();
        if stored.is_some_and(|o| o.plan_digest == plan.digest()) {
            Ok(Started {
                id: existing.id.parse()?,
                created: false,
            })
        } else {
            Err(BatchError::IdempotencyConflict)
        }
    }

    #[allow(clippy::type_complexity)]
    fn parts(
        &self,
        plan: &BatchPlan,
        id: &BatchId,
        initial: BatchState,
    ) -> Result<(NewBatch, Vec<NewRow>, Option<RecordsBlob>, TemplateBlob), BatchError> {
        let secrets = plan.contains_secrets();
        let preview = plan.preview();
        let options = StoredOptions {
            title: plan.title().to_owned(),
            reprint_safe: plan.reprint_safe(),
            untrusted: plan.untrusted_values(),
            origin: if preview.origin.is_local_file() {
                "local-file".into()
            } else {
                "unattended".into()
            },
            plan_digest: plan.digest().to_owned(),
            options: serde_json::to_value(plan.options())
                .map_err(|_| BatchError::Store("options are not serializable".into()))?,
        };
        let options_json = serde_json::to_string(&options)
            .map_err(|_| BatchError::Store("options are not serializable".into()))?;
        let template = serde_json::to_vec(plan.template())
            .map_err(|_| BatchError::Store("template is not serializable".into()))?;
        let copies_of = copies_by_row(plan.chunks());
        let records = if secrets {
            None
        } else {
            let lines = encode_records(
                plan.template(),
                plan.ready_records()
                    .map(|(n, r)| (n, copies_of.get(&n).copied().unwrap_or(plan.copies()), r)),
            )?;
            Some(RecordsBlob(Bytes::from(lines)))
        };
        let rows = plan
            .ready_records()
            .map(|(row_no, _)| NewRow {
                row_no,
                state: CoreRow::Pending,
                error_code: None,
                skip_reason: None,
                source_line: None,
                issue_kind: None,
                member: None,
                group_no: None,
            })
            .collect();
        let new = NewBatch {
            id: id.to_string(),
            title: plan.title().to_owned(),
            kind: BatchKind::Batch,
            template_id: Some(plan.template().id.to_string()),
            printer: plan.printer().clone(),
            state: to_core_state(initial),
            pause_reason: None,
            chunk_size: plan.chunk_size(),
            copies: plan.copies(),
            render_time: plan.render_time(),
            options_json,
            idempotency_key: plan.idempotency_key().map(str::to_owned),
            label_total: preview.physical_labels,
            source_sha256: plan.source_sha256().map(str::to_owned),
            mapping_sha256: plan.mapping_sha256().map(str::to_owned),
            resumable: !secrets,
            contains_secrets: secrets,
            queue_seq: None,
        };
        Ok((new, rows, records, TemplateBlob(Bytes::from(template))))
    }

    /// The unfinished batches, ready for [`Runner::recover`](crate::Runner::recover). A batch
    /// that fails its integrity checks is set to `Failed` (see [`CoreStore::recover`]) and left
    /// out; use `recover` to see which.
    ///
    /// # Errors
    /// As [`CoreStore::recover`].
    pub async fn load_unfinished(
        &self,
        config: &BatchConfig,
    ) -> Result<Vec<StoredBatch>, BatchError> {
        Ok(self.recover(config).await?.loaded)
    }

    /// Recover the batches a restart left behind (BAT-50, BAT-53, BAT-54). Call it once at
    /// start, before any runner drives a batch: it sweeps orphans and can set a batch to
    /// `Failed`, which a running batch must not see.
    ///
    /// Orphan spool directories are swept first. Each unfinished batch is read back from its
    /// own snapshot and records: chunks are rebuilt by the same deterministic planner and
    /// checked against the chunk numbers the journal holds. A batch with secrets has no
    /// records file, so its chunks come from the journal's rows.
    ///
    /// A batch whose files are missing, unreadable or altered (hash mismatch, BAT-54), or whose
    /// rows do not match its records, does not stop the others: it is set to `Failed` with
    /// `E_JOURNAL`, keeps its rows as they were, and appears in [`Recovery::failed`]. Nothing of
    /// it is sent again.
    ///
    /// # Errors
    /// `Core` when the journal itself cannot be read or a failed batch cannot be marked.
    pub async fn recover(&self, config: &BatchConfig) -> Result<Recovery, BatchError> {
        let swept_orphans = self.sweep_orphans().await?;
        let mut loaded = Vec::new();
        let mut failed = Vec::new();
        let mut deferred = Vec::new();
        for rec in self.log.load_unfinished().await.map_err(core)? {
            // A pack run has its own snapshot and records; `PackRuns::recover` loads it.
            if rec.kind != BatchKind::Batch {
                continue;
            }
            let id = rec.id.clone();
            match self.load(rec, config).await {
                Ok(batch) => loaded.push(batch),
                Err(LoadFault::Proven) => {
                    self.log
                        .set_state(
                            &id,
                            reyin_core::batch_log::BatchState::Failed,
                            None,
                            Some(ErrorCode::EJournal),
                        )
                        .await
                        .map_err(core)?;
                    failed.push(FailedBatch {
                        id,
                        code: ErrorCode::EJournal,
                    });
                }
                // The journal thread is gone: nothing can be judged or marked.
                Err(LoadFault::Other(BatchError::Core(e))) if e.code == ErrorCode::EInternal => {
                    return Err(BatchError::Core(e));
                }
                Err(LoadFault::Other(e)) => {
                    let code = match &e {
                        BatchError::Core(c) => c.code,
                        _ => ErrorCode::EJournal,
                    };
                    deferred.push(DeferredBatch { id, code });
                }
            }
        }
        Ok(Recovery {
            loaded,
            failed,
            deferred,
            swept_orphans,
        })
    }

    /// Load one batch by id for a runner, whatever its state: the way to retry a
    /// `CompletedWithFailures` batch after a restart ([`recover`](Self::recover) loads
    /// unfinished batches only). It reads the stored snapshot and records and checks their
    /// hashes like `recover`, but changes nothing: no orphan is swept and no batch is marked
    /// `Failed`. A batch with secrets is rebuilt from the journal's rows alone and needs its
    /// values supplied again before a retry (see
    /// [`CoreRunnerHost::prime`](crate::CoreRunnerHost::prime)).
    ///
    /// # Errors
    /// `Core` (`E_BATCH_NOT_FOUND`) for an unknown batch or a journal error; `Store` when the
    /// stored files or rows are not trustworthy (a hash mismatch, a missing file): the batch is
    /// left as it is and cannot be retried.
    pub async fn load_batch(
        &self,
        id: &BatchId,
        config: &BatchConfig,
    ) -> Result<StoredBatch, BatchError> {
        let rec = self.log.info(id.as_str()).await.map_err(core)?;
        if rec.kind != BatchKind::Batch {
            return Err(BatchError::InvalidSpec { field: "kind" });
        }
        self.load(rec, config).await.map_err(|fault| match fault {
            LoadFault::Proven => {
                BatchError::Store("the stored files or rows of this batch cannot be trusted".into())
            }
            LoadFault::Other(e) => e,
        })
    }

    /// Remove spool directories that have no batch row and are at least an hour old (a
    /// `create` still in flight is never touched). Core already sweeps all of them when it
    /// starts, before any create can run. Returns how many were removed.
    ///
    /// # Errors
    /// `Core` for a spool directory that cannot be listed.
    pub async fn sweep_orphans(&self) -> Result<usize, BatchError> {
        self.log.sweep_orphans().await.map_err(core)
    }

    /// Delete terminal batches last changed at least `retention` before `now`, with their
    /// rows and spool directories (BAT-56). Returns how many were deleted. Batches that are
    /// not terminal are never deleted. `retention` is
    /// [`BatchConfig::retention`](crate::BatchConfig), 7 days by default; deletion is not a
    /// secure erase (see the module documentation).
    ///
    /// # Errors
    /// `Core` for journal errors.
    pub async fn prune_expired(
        &self,
        retention: Duration,
        now: OffsetDateTime,
    ) -> Result<usize, BatchError> {
        let cutoff = time::Duration::try_from(retention)
            .ok()
            .and_then(|r| now.checked_sub(r));
        // A retention too long to subtract keeps everything.
        let Some(cutoff) = cutoff else { return Ok(0) };
        self.log.prune(cutoff).await.map_err(core)
    }

    /// The retention job's one step: [`prune_expired`](Self::prune_expired) with the
    /// configured retention ([`BatchConfig::retention`], 7 days by default). A service runs it
    /// at start and then periodically; it is safe to run at any time and as often as wanted.
    ///
    /// A batch is deleted when it is terminal (`Completed`, `Canceled`, `Failed`, or
    /// `CompletedWithFailures` that nobody retried) and **strictly more than** the retention
    /// has passed since it last changed (journal time, whole seconds). A batch exactly at the
    /// boundary stays one more second. A batch that is not terminal is never deleted, however
    /// old: a retry that is running keeps its batch alive.
    ///
    /// # Errors
    /// `Core` for journal errors.
    pub async fn prune(
        &self,
        config: &BatchConfig,
        now: OffsetDateTime,
    ) -> Result<usize, BatchError> {
        self.prune_expired(config.retention, now).await
    }

    /// Delete one terminal batch now, with its rows and spool directory (BAT-56). A batch that
    /// is `Pending`, `Running`, `Paused` or `Canceling` is refused and nothing is changed:
    /// cancel it and wait for `Canceled` first. Values held in memory for a batch (a
    /// [`CoreRunnerHost`](crate::CoreRunnerHost) primed with it) are the caller's to
    /// [`forget`](crate::CoreRunnerHost::forget).
    ///
    /// # Errors
    /// `Core` (`E_BATCH_STATE`) when the batch is not terminal.
    pub async fn delete(&self, batch: &BatchId) -> Result<(), BatchError> {
        self.log.delete(batch.as_str()).await.map_err(core)
    }

    async fn load(&self, rec: BatchRecord, config: &BatchConfig) -> Result<StoredBatch, LoadFault> {
        // A journal id that is not a ULID cannot name a spool directory: proven bad.
        let id: BatchId = rec.id.parse().map_err(|_| LoadFault::Proven)?;
        let mut journal_rows = Vec::new();
        let mut from = None;
        loop {
            let page = self
                .log
                .rows(
                    &rec.id,
                    RowFilter {
                        states: Vec::new(),
                        from_row: from,
                        limit: 1000,
                    },
                )
                .await
                .map_err(|e| LoadFault::Other(core(e)))?;
            let last = page.last().map(|r| r.row_no);
            let full = page.len() == 1000;
            journal_rows.extend(page);
            match (full, last) {
                (true, Some(n)) => from = Some(n + 1),
                _ => break,
            }
        }
        // The snapshot must be there, match its hash (BAT-54) and be a label, even though only
        // a later chunk reads it: a batch that cannot send its next chunk fails now. A batch
        // with secrets never sends again, so it does not need its snapshot.
        if !rec.contains_secrets {
            let snapshot = self
                .log
                .read_template_checked(&rec)
                .await
                .map_err(LoadFault::from_file)?;
            serde_json::from_slice::<reyin_model::label::LabelDocument>(&snapshot)
                .map_err(|_| LoadFault::Proven)?;
        }
        // Rows that pre-validation refused do not belong to any chunk.
        let ready: Vec<_> = journal_rows
            .iter()
            .filter(|r| {
                !matches!(
                    from_core_row(r),
                    RowState::Skipped(crate::SkipReason::Invalid(_))
                )
            })
            .collect();
        let chunks = if rec.contains_secrets {
            self.chunks_from_journal(&rec, &ready)
        } else {
            let bytes = self
                .log
                .read_records_checked(&rec)
                .await
                .map_err(LoadFault::from_file)?;
            let stored = StoredRecords::parse(&bytes).map_err(|_| LoadFault::Proven)?;
            self.chunks_from_records(&rec, &ready, &stored)
        }
        // Rows that do not fit the records, or chunks that break a limit, are proven bad.
        .map_err(|_| LoadFault::Proven)?;
        let mut setup = RunnerSetup::new(
            id.clone(),
            rec.render_time,
            // Core refuses a batch job without the flag, so a stored batch is untrusted
            // whatever its options say; the stored value can only agree.
            true,
            rec.contains_secrets,
        );
        setup.window = config.window;
        setup.max_consecutive_chunk_failures = config.max_consecutive_chunk_failures;
        setup.auto_resume = config.auto_resume;
        setup.chunk_size = rec.chunk_size;
        setup.max_attempts = config.max_attempts;
        let recovered = RecoveredBatch::new(
            from_core_state(rec.state),
            parse_reason(rec.pause_reason.as_deref()),
            chunks,
        )
        .with_last_chunk(rec.last_chunk);
        Ok(StoredBatch {
            id,
            setup,
            recovered,
        })
    }

    fn chunks_from_records(
        &self,
        rec: &BatchRecord,
        ready: &[&reyin_core::batch_log::BatchRowRecord],
        stored: &StoredRecords,
    ) -> Result<Vec<RecoveredChunk>, BatchError> {
        let mismatch = || BatchError::Store("stored rows do not match the records file".into());
        if stored.len() != ready.len() {
            return Err(mismatch());
        }
        let planned: Vec<PlannedRow> = stored
            .iter()
            .map(|(n, c, r)| PlannedRow::new(n, record_bytes(r)).with_copies(c))
            .collect();
        let chunks = plan_chunks(&planned, rec.copies, rec.chunk_size)?;
        // The planner numbers its chunks 1..=planned; a row journaled in a higher chunk was
        // retried and belongs to the chunk a retry made.
        let planned_last = chunks.len() as u32;
        let by_row: BTreeMap<u32, &reyin_core::batch_log::BatchRowRecord> =
            ready.iter().map(|r| (r.row_no, *r)).collect();
        let mut out = Vec::with_capacity(chunks.len());
        for chunk in chunks {
            let mut states = Vec::with_capacity(chunk.rows.len());
            let mut attempts = Vec::with_capacity(chunk.rows.len());
            let mut gone = Vec::with_capacity(chunk.rows.len());
            let mut job: Option<JobId> = None;
            for n in &chunk.rows {
                let row = by_row.get(n).ok_or_else(mismatch)?;
                let taken = match row.chunk_no {
                    None => false,
                    Some(c) if c == chunk.chunk_no => false,
                    Some(c) if c > planned_last => true,
                    Some(_) => return Err(mismatch()),
                };
                // A taken-over row carries the later chunk's job, not this chunk's.
                if !taken {
                    job = job.or(row.job);
                }
                states.push(from_core_row(row));
                attempts.push(row.attempts);
                gone.push(taken);
            }
            out.push(
                RecoveredChunk::new(chunk, job, states)
                    .with_attempts(attempts)
                    .with_superseded(gone),
            );
        }
        // The chunks retries made: the rows the journal holds in a chunk above the planned
        // ones, shaped by the stored copies and sizes.
        let sizes: BTreeMap<u32, (u32, usize)> = stored
            .iter()
            .map(|(n, c, r)| (n, (c, record_bytes(r))))
            .collect();
        let mut groups: BTreeMap<u32, Vec<&reyin_core::batch_log::BatchRowRecord>> =
            BTreeMap::new();
        for row in ready {
            if let Some(c) = row.chunk_no.filter(|c| *c > planned_last) {
                groups.entry(c).or_default().push(row);
            }
        }
        for (no, mut rows) in groups {
            rows.sort_unstable_by_key(|r| r.row_no);
            let mut chunk = Chunk {
                chunk_no: no,
                rows: Vec::with_capacity(rows.len()),
                labels: 0,
                row_copies: Vec::with_capacity(rows.len()),
                record_bytes: 0,
            };
            for r in &rows {
                let (copies, bytes) = sizes.get(&r.row_no).ok_or_else(mismatch)?;
                chunk.rows.push(r.row_no);
                chunk.row_copies.push(*copies);
                chunk.labels = chunk.labels.saturating_add(*copies);
                chunk.record_bytes = chunk.record_bytes.saturating_add(*bytes);
            }
            let job = rows.iter().find_map(|r| r.job);
            let states = rows.iter().map(|r| from_core_row(r)).collect();
            out.push(
                RecoveredChunk::new(chunk, job, states)
                    .with_attempts(rows.iter().map(|r| r.attempts).collect())
                    .from_retry(),
            );
        }
        Ok(out)
    }

    fn chunks_from_journal(
        &self,
        rec: &BatchRecord,
        ready: &[&reyin_core::batch_log::BatchRowRecord],
    ) -> Result<Vec<RecoveredChunk>, BatchError> {
        // Copies per row were not stored (no records file): the batch's copies stand in. The
        // rows of a secret batch are never sent again, so only the shape matters.
        let mut grouped: BTreeMap<u32, Vec<&reyin_core::batch_log::BatchRowRecord>> =
            BTreeMap::new();
        let mut unqueued = Vec::new();
        for r in ready {
            match r.chunk_no {
                Some(n) => grouped.entry(n).or_default().push(r),
                None => unqueued.push(*r),
            }
        }
        let mut out = Vec::new();
        // Copies are the batch's (the journal holds no per-row copies without a records file): a
        // retry of a secret batch takes the real copies from the host that was primed again, never
        // from these shapes, which only describe rows already settled.
        // A group with a row at or below the highest row of the groups before it can only be
        // a retry's chunk (the planner's chunks rise); it is shaped the same way.
        let mut highest = 0u32;
        for (no, rows) in grouped {
            let chunk = Chunk {
                chunk_no: no,
                rows: rows.iter().map(|r| r.row_no).collect(),
                labels: rows.len() as u32 * rec.copies,
                row_copies: vec![rec.copies; rows.len()],
                record_bytes: 0,
            };
            let retry = rows.first().is_some_and(|r| r.row_no <= highest);
            highest = highest.max(rows.last().map_or(0, |r| r.row_no));
            let job = rows.iter().find_map(|r| r.job);
            let states = rows.iter().map(|r| from_core_row(r)).collect();
            let c = RecoveredChunk::new(chunk, job, states)
                .with_attempts(rows.iter().map(|r| r.attempts).collect());
            out.push(if retry { c.from_retry() } else { c });
        }
        if !unqueued.is_empty() {
            let planned: Vec<PlannedRow> = unqueued
                .iter()
                .map(|r| PlannedRow::new(r.row_no, 0))
                .collect();
            let base = out
                .last()
                .map_or(0, |c| c.chunk.chunk_no)
                .max(rec.last_chunk);
            for mut chunk in plan_chunks(&planned, rec.copies, rec.chunk_size)? {
                chunk.chunk_no += base;
                let states = chunk
                    .rows
                    .iter()
                    .map(|n| {
                        unqueued
                            .iter()
                            .find(|r| r.row_no == *n)
                            .map_or(RowState::Pending, |r| from_core_row(r))
                    })
                    .collect();
                let attempts = chunk
                    .rows
                    .iter()
                    .map(|n| {
                        unqueued
                            .iter()
                            .find(|r| r.row_no == *n)
                            .map_or(0, |r| r.attempts)
                    })
                    .collect();
                out.push(RecoveredChunk::new(chunk, None, states).with_attempts(attempts));
            }
        }
        Ok(out)
    }
}

/// Copies per row from the planned chunks.
fn copies_by_row(chunks: &[Chunk]) -> BTreeMap<u32, u32> {
    chunks
        .iter()
        .flat_map(|c| c.rows.iter().copied().zip(c.row_copies.iter().copied()))
        .collect()
}

impl RunnerStore for CoreStore {
    async fn set_state(
        &self,
        batch: &BatchId,
        state: BatchState,
        reason: Option<&BatchPauseReason>,
    ) -> Result<(), BatchError> {
        self.log
            .set_state(
                batch.as_str(),
                to_core_state(state),
                reason.map(reason_text),
                None::<ErrorCode>,
            )
            .await
            .map_err(core)
    }

    async fn queue_chunk(
        &self,
        batch: &BatchId,
        chunk_no: u32,
        rows: &[u32],
    ) -> Result<(), BatchError> {
        self.log
            .queue_chunk(batch.as_str(), chunk_no, rows)
            .await
            .map_err(core)
    }

    async fn attach_job(
        &self,
        batch: &BatchId,
        chunk_no: u32,
        job: &JobId,
    ) -> Result<(), BatchError> {
        self.log
            .attach_job(batch.as_str(), chunk_no, *job)
            .await
            .map_err(core)
    }

    async fn mark_rows(&self, batch: &BatchId, updates: &[RowUpdate]) -> Result<(), BatchError> {
        for part in updates.chunks(reyin_core::batch_log::MAX_ROWS_PER_CALL) {
            let core_updates: Vec<CoreUpdate> = part
                .iter()
                .map(|u| {
                    let (state, error_code, skip) = to_core_row(u.state);
                    CoreUpdate {
                        row_no: u.row_no,
                        state,
                        error_code,
                        skip_reason: skip.map(str::to_owned),
                        attempts: u.attempts,
                    }
                })
                .collect();
            self.log
                .mark_rows(batch.as_str(), &core_updates)
                .await
                .map_err(core)?;
        }
        Ok(())
    }
}
