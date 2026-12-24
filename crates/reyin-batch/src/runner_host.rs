//! What the runner needs from the outside, as two small traits: the print engine
//! ([`RunnerHost`]) and the batch journal ([`RunnerStore`]).
//!
//! This crate does not depend on `reyin-core`. A host adapts a core `Manager` to
//! [`RunnerHost`] and the batch log of the journal to [`RunnerStore`]; the in-memory
//! doubles of the `test-util` feature (`testing` module) implement both for tests.
//!
//! Nothing here carries a cell value. A chunk is named by numbers only: the batch id,
//! the chunk number and the numbers of its rows. The host looks the records up in the
//! hashed snapshot it owns, so no value passes through the runner, its events or its
//! errors.

use std::fmt;
use std::future::Future;

use reyin_model::ids::JobId;
use reyin_model::{Error, ErrorCode};
use time::OffsetDateTime;

use crate::{
    BatchError, BatchId, BatchPauseReason, BatchState, JobSnapshot, ResumeFrom, RetryRow, RowState,
};

/// The idempotency key of one chunk: the batch id and the chunk number, nothing else.
///
/// It is derived from two identifiers the batch layer created itself, never from a cell
/// value, a file name or anything a data source supplies, so a hostile row cannot choose
/// or collide with a key. The text uses only `A-Z a-z 0-9 : -`.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ChunkKey(String);

impl ChunkKey {
    /// The key of chunk `chunk_no` of `batch`.
    pub fn new(batch: &BatchId, chunk_no: u32) -> Self {
        Self(format!("{batch}:{chunk_no}"))
    }

    /// The text form.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ChunkKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// One chunk to submit to core as one job (origin `Batch { batch, chunk }`).
///
/// Row `k` of `rows` owns the next `row_copies[k]` labels of the job, in order (record
/// major, the copies of one row adjacent). The host resolves the rows from its stored
/// records, with the pinned `render_time`, and core allocates counters when it accepts
/// the job.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ChunkSubmission<'a> {
    /// The batch.
    pub batch: &'a BatchId,
    /// The chunk number, from 1.
    pub chunk_no: u32,
    /// The key of this chunk (see [`ChunkKey`]). A host that can store it makes a second
    /// submission with the same key fail or return the existing job.
    pub key: ChunkKey,
    /// The `row_no` of each row, ascending.
    pub rows: &'a [u32],
    /// Labels each row owns, in order.
    pub row_copies: &'a [u32],
    /// Physical labels of the job (the sum of `row_copies`, at most 1000).
    pub labels: u32,
    /// The batch's pinned render time (every chunk, retried ones included).
    pub render_time: OffsetDateTime,
    /// Set `SubmitRequest.untrusted_values` on the job.
    pub untrusted_values: bool,
    /// The job holds secrets and lives in memory only.
    pub contains_secrets: bool,
}

/// One row's new state, as written to the journal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RowUpdate {
    /// The row's number.
    pub row_no: u32,
    /// Its new state.
    pub state: RowState,
    /// The new attempt count, when it changes. Only a retry writes it.
    pub attempts: Option<u32>,
}

impl RowUpdate {
    /// A change of one row.
    pub fn new(row_no: u32, state: RowState) -> Self {
        Self {
            row_no,
            state,
            attempts: None,
        }
    }

    /// The same update, also setting the row's attempt count.
    #[must_use]
    pub fn with_attempts(mut self, attempts: u32) -> Self {
        self.attempts = Some(attempts);
        self
    }
}

/// The print engine, as the runner sees it. Every method is safe to call again.
pub trait RunnerHost: Send + Sync {
    /// Submit one chunk as one core job and return its id.
    ///
    /// Contract: return `Err` as a definite refusal only, when core did not accept the
    /// chunk and will not (too large, invalid, unsupported). When the outcome is unknown
    /// (a timeout, a journal or internal error, a lost reply) return an error that is
    /// `retryable` or has a code of that kind (`E_JOURNAL`, `E_INTERNAL`,
    /// `E_TRANSPORT_TIMEOUT`, `E_TRANSPORT_GONE`): the runner then keeps the chunk
    /// recorded and looks it up instead of marking its rows `Failed`.
    ///
    /// The runner calls this at most once per chunk, and only after it has recorded the
    /// chunk's rows as queued and looked the chunk up with [`find_chunk_job`]
    /// when a previous attempt may have reached core.
    ///
    /// [`find_chunk_job`]: RunnerHost::find_chunk_job
    fn submit_chunk(
        &self,
        chunk: &ChunkSubmission<'_>,
    ) -> impl Future<Output = Result<JobId, Error>> + Send;

    /// The job core holds for `(batch, chunk_no)`, found by the job's origin, or `None`
    /// when core never accepted that chunk.
    fn find_chunk_job(
        &self,
        batch: &BatchId,
        chunk_no: u32,
    ) -> impl Future<Output = Result<Option<JobId>, Error>> + Send;

    /// What core says about a job now. `E_JOB_NOT_FOUND` means the job is gone.
    fn job_snapshot(&self, job: &JobId) -> impl Future<Output = Result<JobSnapshot, Error>> + Send;

    /// Cancel a job (`Job::cancel`). Canceling a finished job succeeds without effect.
    fn cancel_job(&self, job: &JobId) -> impl Future<Output = Result<(), Error>> + Send;

    /// Resume a job that core paused for a person (`Job::resume`), with the person's choice.
    /// Core refuses a job that is not paused. The runner calls this only after it has
    /// recorded the rows it expects to be sent again, so a crash in between leaves them
    /// doubtful again, never printed.
    ///
    /// The default refuses (`E_UNSUPPORTED_OPTION`): a host that cannot resume a core job
    /// fails closed and the rows stay doubtful.
    fn resume_job(
        &self,
        job: &JobId,
        from: ResumeFrom,
    ) -> impl Future<Output = Result<(), Error>> + Send {
        let _ = (job, from);
        async {
            Err(Error::new(
                ErrorCode::EUnsupportedOption,
                "this host cannot resume a job",
            ))
        }
    }

    /// Release a job that core holds (`Job::release`). The runner calls this only for a chunk
    /// job that core held at a restart before it started (reason `HostRestarted`), when a
    /// person resumes the batch: nothing of it was sent, so nothing can print twice.
    ///
    /// The default refuses (`E_UNSUPPORTED_OPTION`): the job stays held and the batch waits.
    fn release_job(&self, job: &JobId) -> impl Future<Output = Result<(), Error>> + Send {
        let _ = job;
        async {
            Err(Error::new(
                ErrorCode::EUnsupportedOption,
                "this host cannot release a job",
            ))
        }
    }

    /// A chunk's job reached a terminal state in core, or core no longer knows it. The
    /// runner calls it every time it learns that, and it can call it again for the same
    /// chunk. A host that holds secret values for the chunk's rows overwrites them here
    /// (LP-823). The default does nothing.
    fn chunk_ended(&self, batch: &BatchId, chunk_no: u32, rows: &[u32]) {
        let _ = (batch, chunk_no, rows);
    }

    /// The batch reached a final or finished state (`Completed`, `CompletedWithFailures`,
    /// `Canceled`, `Failed`). A host that holds secret values for it overwrites all of them.
    /// The default does nothing.
    fn run_ended(&self, batch: &BatchId) {
        let _ = batch;
    }

    /// The copies and record size of stored rows, for building retry chunks (rows ascending).
    ///
    /// The host must answer from values it holds **in memory** or reads from the hashed
    /// snapshot of a batch that stores its records. A batch with secrets after a restart
    /// holds neither: return `E_BATCH_STATE` and the retry fails with
    /// [`BatchError::NotResumable`] until the secrets are supplied again. Never read secret
    /// values from disk, and never return a value: sizes only.
    ///
    /// The default answers `E_BATCH_STATE` (records not available): a host that does not
    /// implement it cannot be retried, which fails closed.
    fn retry_rows(
        &self,
        batch: &BatchId,
        rows: &[u32],
    ) -> impl Future<Output = Result<Vec<RetryRow>, Error>> + Send {
        let _ = (batch, rows);
        async {
            Err(Error::new(
                ErrorCode::EBatchState,
                "the records of this batch are not available",
            ))
        }
    }
}

/// The batch journal, as the runner sees it. Every write is durable before it returns
/// and idempotent: writing the same thing again is not an error.
pub trait RunnerStore: Send + Sync {
    /// Record the batch state and, for `Paused`, the reason.
    fn set_state(
        &self,
        batch: &BatchId,
        state: BatchState,
        reason: Option<&BatchPauseReason>,
    ) -> impl Future<Output = Result<(), BatchError>> + Send;

    /// Record that the rows of a chunk are queued for submission, job id still unset
    /// (the first step of submit-once).
    fn queue_chunk(
        &self,
        batch: &BatchId,
        chunk_no: u32,
        rows: &[u32],
    ) -> impl Future<Output = Result<(), BatchError>> + Send;

    /// Record the core job of a chunk (the last step of submit-once).
    fn attach_job(
        &self,
        batch: &BatchId,
        chunk_no: u32,
        job: &JobId,
    ) -> impl Future<Output = Result<(), BatchError>> + Send;

    /// Write changed rows, at most 1000 per call, in one transaction.
    fn mark_rows(
        &self,
        batch: &BatchId,
        updates: &[RowUpdate],
    ) -> impl Future<Output = Result<(), BatchError>> + Send;
}

/// Whether a host error means the job no longer exists.
pub(crate) fn job_gone(e: &Error) -> bool {
    e.code == ErrorCode::EJobNotFound
}
