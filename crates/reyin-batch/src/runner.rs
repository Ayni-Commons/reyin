//! The batch runner: windowed chunk submission that sends each chunk at most once,
//! pause, cancel, resume and recovery after a restart.
//!
//! A [`Runner`] drives one batch. It owns the batch state, the state of every ready row
//! and the link from each chunk to its core job, and it reaches the outside only through
//! [`RunnerHost`] (the print engine) and [`RunnerStore`] (the journal). It is a plain
//! object with `&mut self` methods: the service that owns it runs it as one task fed by
//! a command channel, so calls never overlap and no lock is held across an await.
//!
//! # Submit once
//!
//! For each chunk, in this order:
//!
//! 1. `queue_chunk`: the rows become `Queued`, job id unset, durably;
//! 2. `submit_chunk`: one core job, origin `Batch { batch, chunk }`;
//! 3. `attach_job`: the job id is recorded.
//!
//! A chunk whose rows are recorded but whose job is unknown might have reached core
//! (a crash, or an error with an unknown outcome). The runner then asks core for the
//! job of `(batch, chunk)` and only submits when there is none. A chunk that has a job
//! is never submitted again, whatever the job's state.
//!
//! # Persist, then remember
//!
//! Every change is written to the store first and kept in memory afterwards, so memory
//! never runs ahead of the journal. A store error is returned to the caller and leaves
//! the runner as it was; the owner decides whether to call [`Runner::fail`].
//!
//! # Pause and cancel
//!
//! `pause` stops new submissions; chunks already in core finish. `cancel` stops
//! submissions, cancels every live job and settles rows with [`reconcile_chunk_rows`], so
//! a row that may be in flight becomes `Interrupted`, never `Skipped`. The batch is
//! `Canceled` only when every job is terminal. Repeating `pause`, `cancel`, `resume` or
//! `release` is not an error.
//!
//! # Retry and doubtful rows
//!
//! [`Runner::retry_failed`] and [`Runner::resolve_interrupted`] are in the `retry` module (see
//! [`crate::ResumeFrom`] and [`crate::RetryReport`] for the contract). In short:
//!
//! * A retry works only on a `CompletedWithFailures` batch, whose jobs have all ended. It puts
//!   the batch back to `Running`, then, chunk by chunk, writes the attempt count and records
//!   the rows as queued in a **new chunk number** (`last issued + 1`, never reused), and the
//!   normal submit-once path sends it. A crash at any call leaves the rows `Failed` or
//!   recorded for submission, never sent twice.
//! * A row may belong to several chunks over time (its original one, then each retry); only
//!   the latest owns it. Earlier slots are marked superseded and are ignored by counts.
//! * `resolve_interrupted` never guesses: rows are recorded as queued first, then core is
//!   told the person's choice; a crash in between makes the rows doubtful again.
//!
//! # Decisions where the specification left room
//!
//! Each was settled the safer way:
//!
//! 1. The lookup of a chunk's job by `(batch, chunk)` is a [`RunnerHost`] method, not a
//!    store method: core is the authority on what it accepted.
//! 2. `resume` and `release` on a `Running` batch succeed without effect, so a double
//!    click is not an error.
//! 3. A store error is returned and leaves the runner as it was. The runner never marks
//!    the batch `Failed` by itself; the owner calls [`Runner::fail`].
//! 4. When core cannot be asked whether it holds a chunk, the batch pauses with reason
//!    `Error` and the chunk is never sent blindly; it is looked up first next time.
//! 5. A job that core no longer knows makes its unfinished rows `Interrupted`, never
//!    resent and never `Failed`.
//! 6. A job paused for a printer reason pauses the batch once per chunk, so a person's
//!    `resume` is not undone; a person's `pause` is not undone by the printer coming back.
//!    After a restart a paused batch is always `Paused` with reason `Restart` until a
//!    person resumes it (unless `auto_resume`).
//! 7. After a restart a batch with secrets finishes with its unfinished rows `Interrupted`;
//!    the row table has no direct move from `Pending` to `Interrupted`, so `Queued` is
//!    written first.
//!
//! # Not implemented yet
//!
//! * `Batch::resolve_interrupted`, `BatchService::delete` and the periodic retention job exist
//!   here only as the runner method (`Runner::resolve_interrupted`) and the store steps
//!   (`CoreStore::delete`, `CoreStore::prune`); the service that owns batches is a later package.
//! * Batch events and the task-per-batch wrapper with its command channel (the service,
//!   lifecycle package).
//! * The `retryable` flag on `Failed` rows: `RowState::Failed` carries only the code. The
//!   specification's row table and journal columns do not store it, and a retry does not
//!   depend on it (every `Failed` row is retried within the attempt cap).
//! * A retry with a new render time (`RetryOptions::repin_now`): core has no place to
//!   persist it, so a restart would silently use the old one. It is refused.
//! * The adapters over core and the journal live in the `core` feature (`CoreRunnerHost`,
//!   `CoreStore`, `CorePlanHost`, `LocalUser`); the service that owns runners is a later
//!   package.

use std::collections::{BTreeMap, BTreeSet};

use reyin_model::event::{JobState, PauseReason};
use reyin_model::ids::JobId;
use time::OffsetDateTime;

use crate::limits::{
    DEFAULT_CHUNK_SIZE, MAX_COPIES, MAX_LABELS, MAX_LABELS_PER_CHUNK, MAX_ROWS, MAX_RUN_IN_FLIGHT,
    MAX_WINDOW,
};
use crate::runner_host::job_gone;
use crate::{
    BatchConfig, BatchError, BatchId, BatchOp, BatchPauseReason, BatchPlan, BatchState,
    BatchTransition, CancelOrigin, Chunk, ChunkKey, ChunkSubmission, JobSnapshot, ResumeFrom,
    RowCounts, RowOp, RowState, RowUpdate, RunnerHost, RunnerStore, reconcile_chunk_rows,
};
use reyin_model::ErrorCode;

/// Where a chunk goes: a printer lane and the media (label size) it needs.
///
/// A plain batch has one lane. A pack run has one lane per printer: the window of chunks in
/// flight applies to each lane on its own (LP-404), and a chunk that needs another media than
/// the last one sent on its lane waits until the lane has drained and a person confirms the
/// roll with [`Runner::resume_lane`] (LP-815). Both numbers are opaque to the runner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default, PartialOrd, Ord)]
#[non_exhaustive]
pub struct Lane {
    /// The lane (a printer of the run).
    pub id: u32,
    /// The media class (a label size) the chunk needs.
    pub media: u32,
}

impl Lane {
    /// Lane `id` with media class `media`.
    pub fn new(id: u32, media: u32) -> Self {
        Self { id, media }
    }
}

/// Fixed settings of one run: the pinned values every chunk is submitted with.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct RunnerSetup {
    /// The batch.
    pub batch: BatchId,
    /// The one render time of every chunk.
    pub render_time: OffsetDateTime,
    /// Set `untrusted_values` on every job.
    pub untrusted_values: bool,
    /// The batch holds secrets: it is not resumable after a restart (BAT-52).
    pub contains_secrets: bool,
    /// Chunks in flight, `1..=4`.
    pub window: u8,
    /// Chunk failures in a row before the batch pauses.
    pub max_consecutive_chunk_failures: u8,
    /// Keep a `Running` batch running after a restart.
    pub auto_resume: bool,
    /// Rows per chunk of a retry, `1..=1000` (the batch's own `chunk_size`).
    pub chunk_size: u32,
    /// Retries a row may have had: a row with this many is not retried again, `1..`.
    pub max_attempts: u8,
}

impl RunnerSetup {
    /// Settings from a plan and the service configuration.
    pub fn from_plan(batch: BatchId, plan: &BatchPlan, config: &BatchConfig) -> Self {
        Self {
            batch,
            render_time: plan.render_time(),
            untrusted_values: plan.untrusted_values(),
            contains_secrets: plan.contains_secrets(),
            window: config.window,
            max_consecutive_chunk_failures: config.max_consecutive_chunk_failures,
            auto_resume: config.auto_resume,
            chunk_size: plan.chunk_size(),
            max_attempts: config.max_attempts,
        }
    }

    /// Settings with the registry defaults (window 2, three failures, no auto resume).
    pub fn new(
        batch: BatchId,
        render_time: OffsetDateTime,
        untrusted_values: bool,
        contains_secrets: bool,
    ) -> Self {
        let c = BatchConfig::default();
        Self {
            batch,
            render_time,
            untrusted_values,
            contains_secrets,
            window: c.window,
            max_consecutive_chunk_failures: c.max_consecutive_chunk_failures,
            auto_resume: c.auto_resume,
            chunk_size: DEFAULT_CHUNK_SIZE,
            max_attempts: c.max_attempts,
        }
    }

    fn validate(&self) -> Result<(), BatchError> {
        if !(1..=MAX_WINDOW).contains(&self.window) {
            return Err(BatchError::InvalidSpec { field: "window" });
        }
        if self.max_consecutive_chunk_failures == 0 {
            return Err(BatchError::InvalidSpec {
                field: "max_consecutive_chunk_failures",
            });
        }
        if !(1..=MAX_LABELS_PER_CHUNK).contains(&self.chunk_size) {
            return Err(BatchError::InvalidSpec {
                field: "chunk_size",
            });
        }
        if self.max_attempts == 0 {
            return Err(BatchError::InvalidSpec {
                field: "max_attempts",
            });
        }
        Ok(())
    }
}

/// One chunk as the journal holds it after a restart.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct RecoveredChunk {
    /// The planned chunk (rebuilt by the same deterministic planner from the stored snapshot).
    pub chunk: Chunk,
    /// The recorded job id, if any.
    pub job: Option<JobId>,
    /// The journaled state of each row of the chunk, in order.
    pub rows: Vec<RowState>,
    /// The attempts of each row (retries it has had), in order.
    pub attempts: Vec<u32>,
    /// Rows a later chunk took over (a retry): the journal's state of such a row belongs to
    /// the later chunk, so this chunk's slot is ignored.
    pub superseded: Vec<bool>,
    /// A chunk made by a retry: the planner did not make it, the journal's rows did.
    pub retry: bool,
    /// The lane and media of the chunk.
    pub lane: Lane,
}

impl RecoveredChunk {
    /// A planned chunk with its recorded job and row states (no retries).
    pub fn new(chunk: Chunk, job: Option<JobId>, rows: Vec<RowState>) -> Self {
        let n = rows.len();
        Self {
            chunk,
            job,
            rows,
            attempts: vec![0; n],
            superseded: vec![false; n],
            retry: false,
            lane: Lane::default(),
        }
    }

    /// The same chunk on `lane`.
    #[must_use]
    pub fn with_lane(mut self, lane: Lane) -> Self {
        self.lane = lane;
        self
    }

    /// The same chunk with the journal's attempt count of each row.
    #[must_use]
    pub fn with_attempts(mut self, attempts: Vec<u32>) -> Self {
        self.attempts = attempts;
        self
    }

    /// The same chunk with the rows a later chunk took over.
    #[must_use]
    pub fn with_superseded(mut self, superseded: Vec<bool>) -> Self {
        self.superseded = superseded;
        self
    }

    /// The same chunk marked as made by a retry.
    #[must_use]
    pub fn from_retry(mut self) -> Self {
        self.retry = true;
        self
    }
}

/// A batch as the journal holds it after a restart.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct RecoveredBatch {
    /// The journaled state.
    pub state: BatchState,
    /// The journaled pause reason.
    pub pause_reason: Option<BatchPauseReason>,
    /// Every chunk, in order: the planned ones, then the ones retries made.
    pub chunks: Vec<RecoveredChunk>,
    /// The highest chunk number the journal ever issued (0 when unknown). A retry numbers its
    /// chunks above it, so a number is never reused even when its chunk lost all its rows.
    pub last_chunk: u32,
}

impl RecoveredBatch {
    /// A recovered batch.
    pub fn new(
        state: BatchState,
        pause_reason: Option<BatchPauseReason>,
        chunks: Vec<RecoveredChunk>,
    ) -> Self {
        let last_chunk = chunks.iter().map(|c| c.chunk.chunk_no).max().unwrap_or(0);
        Self {
            state,
            pause_reason,
            chunks,
            last_chunk,
        }
    }

    /// The same batch with the journal's highest issued chunk number.
    #[must_use]
    pub fn with_last_chunk(mut self, last_chunk: u32) -> Self {
        self.last_chunk = self.last_chunk.max(last_chunk);
        self
    }
}

/// What one [`Runner::drive`] round did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct DriveOutcome {
    /// The batch state after the round.
    pub state: BatchState,
    /// Row counts after the round.
    pub counts: RowCounts,
    /// Chunks submitted in this round.
    pub submitted: u32,
    /// Chunks with a live core job (the window's occupancy).
    pub in_flight: u32,
}

#[derive(Debug)]
struct ChunkRun {
    chunk: Chunk,
    job: Option<JobId>,
    /// The job may still change (not known to be terminal).
    live: bool,
    rows: Vec<RowState>,
    /// Retries each row has had.
    attempts: Vec<u32>,
    /// Rows a later chunk owns now; the slot is ignored.
    superseded: Vec<bool>,
    lane: Lane,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// No job, every row `Pending`.
    Unsent,
    /// Rows recorded for submission, no job known: core may or may not hold one.
    Recorded,
    /// A job that may still change, or rows still waiting on it.
    InFlight,
    /// Nothing more will happen to this chunk.
    Settled,
}

impl ChunkRun {
    fn active(&self) -> bool {
        self.rows.iter().zip(&self.superseded).any(|(r, gone)| {
            !gone && matches!(r, RowState::Pending | RowState::Queued | RowState::Printing)
        })
    }

    /// The rows this chunk still owns, with their state and attempts.
    fn owned(&self) -> impl Iterator<Item = (u32, RowState, u32)> + '_ {
        self.chunk
            .rows
            .iter()
            .zip(&self.rows)
            .zip(self.attempts.iter().zip(&self.superseded))
            .filter(|(_, (_, gone))| !**gone)
            .map(|((&n, &s), (&a, _))| (n, s, a))
    }

    fn phase(&self) -> Phase {
        match (&self.job, self.active()) {
            (None, false) => Phase::Settled,
            (None, true) => {
                if self.rows.iter().all(|r| *r == RowState::Pending) {
                    Phase::Unsent
                } else {
                    Phase::Recorded
                }
            }
            (Some(_), active) => {
                if self.live || active {
                    Phase::InFlight
                } else {
                    Phase::Settled
                }
            }
        }
    }
}

/// Drives one batch. See the module documentation for the protocol.
pub struct Runner<S, H> {
    store: S,
    host: H,
    setup: RunnerSetup,
    state: BatchState,
    reason: Option<BatchPauseReason>,
    chunks: Vec<ChunkRun>,
    failures: u8,
    /// Chunks whose paused job already paused the batch (so `resume` is not undone).
    noted: BTreeSet<u32>,
    /// The number the next new chunk (a retry's) takes: above every number ever issued.
    next_chunk: u32,
    /// The media of the last chunk sent on each lane.
    lane_media: BTreeMap<u32, u32>,
    /// Lanes that wait for a person to confirm a roll: lane to the media wanted.
    holds: BTreeMap<u32, u32>,
    /// Lanes with a chunk job core held at a restart that stayed held after the person's
    /// resume, because an earlier chunk of the lane still waited. `drive` releases it once that
    /// chunk no longer waits, and no later chunk of the lane is sent before.
    held_back: BTreeSet<u32>,
    /// Lanes with a live job that core no longer resumes ([`expired`]), as the last `sync` read
    /// them. No later chunk of such a lane is sent: its labels would come out after a gap that
    /// only a person can fill.
    expired_lanes: BTreeSet<u32>,
}

impl<S, H> std::fmt::Debug for Runner<S, H> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Runner")
            .field("batch", &self.setup.batch)
            .field("state", &self.state)
            .field("chunks", &self.chunks.len())
            .finish_non_exhaustive()
    }
}

/// Check chunk shapes and totals before anything is allocated for them.
fn validate_chunks<'a>(chunks: impl Iterator<Item = &'a Chunk> + Clone) -> Result<(), BatchError> {
    let (mut rows, mut labels, mut prev) = (0u64, 0u64, 0u32);
    let mut prev_chunk = 0u32;
    for c in chunks {
        if c.rows.is_empty() || c.rows.len() != c.row_copies.len() || c.chunk_no <= prev_chunk {
            return Err(BatchError::InvalidSpec { field: "chunks" });
        }
        prev_chunk = c.chunk_no;
        rows += c.rows.len() as u64;
        if rows > u64::from(MAX_ROWS) {
            return Err(BatchError::TooLarge {
                what: "rows",
                limit: u64::from(MAX_ROWS),
            });
        }
        let mut chunk_labels = 0u64;
        for (&n, &k) in c.rows.iter().zip(&c.row_copies) {
            if n == 0 || n <= prev || !(1..=MAX_COPIES).contains(&k) {
                return Err(BatchError::InvalidSpec { field: "chunks" });
            }
            prev = n;
            chunk_labels += u64::from(k);
        }
        if chunk_labels != u64::from(c.labels) || c.labels > MAX_LABELS_PER_CHUNK {
            return Err(BatchError::InvalidSpec { field: "chunks" });
        }
        labels += chunk_labels;
        if labels > MAX_LABELS {
            return Err(BatchError::TooLarge {
                what: "physical_labels",
                limit: MAX_LABELS,
            });
        }
    }
    if rows == 0 {
        return Err(BatchError::InvalidSpec { field: "rows" });
    }
    Ok(())
}

/// The shape of the chunks a retry made, checked before anything is allocated for them. Their
/// rows are a subset of the batch's rows, in order within one chunk, and may lie below the
/// rows of an earlier chunk; every limit of one chunk still holds.
fn validate_retry_chunks<'a>(chunks: impl Iterator<Item = &'a Chunk>) -> Result<(), BatchError> {
    for c in chunks {
        if c.rows.is_empty()
            || c.rows.len() != c.row_copies.len()
            || c.rows.len() > MAX_LABELS_PER_CHUNK as usize
        {
            return Err(BatchError::InvalidSpec { field: "chunks" });
        }
        let (mut prev, mut labels) = (0u32, 0u64);
        for (&n, &k) in c.rows.iter().zip(&c.row_copies) {
            if n == 0 || n <= prev || n > MAX_ROWS || !(1..=MAX_COPIES).contains(&k) {
                return Err(BatchError::InvalidSpec { field: "chunks" });
            }
            prev = n;
            labels += u64::from(k);
        }
        if labels != u64::from(c.labels) || c.labels > MAX_LABELS_PER_CHUNK {
            return Err(BatchError::InvalidSpec { field: "chunks" });
        }
    }
    Ok(())
}

/// The chunk number after `last`; a batch that has issued every number cannot go on.
fn next_chunk_after(last: u32) -> Result<u32, BatchError> {
    last.checked_add(1).ok_or(BatchError::TooLarge {
        what: "chunks",
        limit: u64::from(u32::MAX),
    })
}

/// Whether a submit error leaves it unknown that core refused the chunk.
fn ambiguous(e: &reyin_model::Error) -> bool {
    use reyin_model::ErrorCode as C;
    e.retryable
        || matches!(
            e.code,
            C::EJournal | C::EInternal | C::ETransportTimeout | C::ETransportGone
        )
}

/// Apply `op` to a row, queueing a `Pending` row first where the table needs it.
fn step(row: RowState, op: RowOp) -> Result<RowState, BatchError> {
    let row = if row == RowState::Pending && op != RowOp::Cancel {
        row.apply(RowOp::Queue)?
    } else {
        row
    };
    row.apply(op)
}

/// Core held the job because it waited for a person for 24 hours: it never resumes it, and its
/// labels not yet sent are never sent.
pub(crate) fn expired(job: &JobSnapshot) -> bool {
    job.state == JobState::Held && matches!(job.pause_reason, Some(PauseReason::Expired))
}

fn map_active(
    rows: &[RowState],
    f: impl Fn(RowState) -> Result<RowState, BatchError>,
) -> Result<Vec<RowState>, BatchError> {
    rows.iter()
        .map(|&r| match r {
            RowState::Pending | RowState::Queued | RowState::Printing => f(r),
            other => Ok(other),
        })
        .collect()
}

impl<S: RunnerStore, H: RunnerHost> Runner<S, H> {
    /// A runner for a batch that was just persisted: every row is `Pending`.
    ///
    /// `state` is the persisted initial state (`Running` or `Pending`). Nothing is
    /// submitted until [`drive`](Self::drive).
    ///
    /// # Errors
    /// `InvalidSpec` for a bad setup, chunk list or initial state, `TooLarge` above the
    /// batch limits (checked before any per-row state is allocated).
    pub fn new(
        store: S,
        host: H,
        setup: RunnerSetup,
        chunks: Vec<Chunk>,
        state: BatchState,
    ) -> Result<Self, BatchError> {
        setup.validate()?;
        if !matches!(state, BatchState::Running | BatchState::Pending) {
            return Err(BatchError::InvalidSpec { field: "state" });
        }
        validate_chunks(chunks.iter())?;
        let chunks = chunks
            .into_iter()
            .map(|chunk| ChunkRun {
                rows: vec![RowState::Pending; chunk.rows.len()],
                attempts: vec![0; chunk.rows.len()],
                superseded: vec![false; chunk.rows.len()],
                chunk,
                job: None,
                live: false,
                lane: Lane::default(),
            })
            .collect::<Vec<_>>();
        let next_chunk =
            next_chunk_after(chunks.iter().map(|c| c.chunk.chunk_no).max().unwrap_or(0))?;
        Ok(Self {
            store,
            host,
            setup,
            state,
            reason: None,
            chunks,
            failures: 0,
            noted: BTreeSet::new(),
            next_chunk,
            lane_media: BTreeMap::new(),
            holds: BTreeMap::new(),
            held_back: BTreeSet::new(),
            expired_lanes: BTreeSet::new(),
        })
    }

    /// Put chunks on lanes (by chunk number). A chunk not named stays on the default lane.
    /// Call it right after [`new`](Self::new); a recovered runner takes its lanes from
    /// [`RecoveredChunk::with_lane`].
    #[must_use]
    pub fn with_lanes(mut self, lanes: &BTreeMap<u32, Lane>) -> Self {
        for c in &mut self.chunks {
            if let Some(l) = lanes.get(&c.chunk.chunk_no) {
                c.lane = *l;
            }
        }
        self
    }

    /// Rebuild a runner from the journal after a restart and reconcile it with core.
    ///
    /// A `Running` batch becomes `Paused` with reason `Restart` unless `auto_resume`;
    /// chunks recorded without a job are looked up in core; live jobs are reconciled.
    /// A batch with secrets cannot be resumed: its unfinished rows become `Interrupted`
    /// and the batch finishes (BAT-52). Nothing is submitted here.
    ///
    /// # Errors
    /// `InvalidSpec` when the recovered rows do not match the chunks; store and core errors.
    pub async fn recover(
        store: S,
        host: H,
        setup: RunnerSetup,
        recovered: RecoveredBatch,
    ) -> Result<Self, BatchError> {
        setup.validate()?;
        validate_chunks(
            recovered
                .chunks
                .iter()
                .filter(|c| !c.retry)
                .map(|c| &c.chunk),
        )?;
        validate_retry_chunks(
            recovered
                .chunks
                .iter()
                .filter(|c| c.retry)
                .map(|c| &c.chunk),
        )?;
        // Chunk numbers rise across the planned and the retry chunks together.
        let mut prev = 0u32;
        for c in &recovered.chunks {
            if c.chunk.chunk_no <= prev {
                return Err(BatchError::InvalidSpec { field: "chunks" });
            }
            prev = c.chunk.chunk_no;
        }
        if recovered.chunks.iter().any(|c| {
            c.rows.len() != c.chunk.rows.len()
                || c.attempts.len() != c.rows.len()
                || c.superseded.len() != c.rows.len()
        }) {
            return Err(BatchError::InvalidSpec { field: "rows" });
        }
        let next_chunk = next_chunk_after(recovered.last_chunk.max(prev))?;
        let chunks = recovered
            .chunks
            .into_iter()
            .map(|c| {
                // The journal's state of a taken-over row belongs to the later chunk.
                let rows = c
                    .rows
                    .iter()
                    .zip(&c.superseded)
                    .map(|(&r, &gone)| if gone { RowState::Interrupted } else { r })
                    .collect();
                ChunkRun {
                    live: c.job.is_some(),
                    job: c.job,
                    rows,
                    attempts: c.attempts,
                    superseded: c.superseded,
                    chunk: c.chunk,
                    lane: c.lane,
                }
            })
            .collect::<Vec<ChunkRun>>();
        // The media of the last chunk that reached core on each lane.
        let mut lane_media = BTreeMap::new();
        for c in &chunks {
            if c.job.is_some() || c.rows.iter().any(|r| *r != RowState::Pending) {
                lane_media.insert(c.lane.id, c.lane.media);
            }
        }
        let mut r = Self {
            store,
            host,
            setup,
            state: recovered.state,
            reason: recovered.pause_reason,
            chunks,
            failures: 0,
            noted: BTreeSet::new(),
            next_chunk,
            lane_media,
            holds: BTreeMap::new(),
            held_back: BTreeSet::new(),
            expired_lanes: BTreeSet::new(),
        };
        r.adopt_recorded().await?;
        let open = matches!(
            r.state,
            BatchState::Pending | BatchState::Running | BatchState::Paused
        );
        if r.setup.contains_secrets && open {
            r.sync().await?;
            // Canceled before the batch can finish, so a crash in between cancels them again at
            // the next start.
            r.cancel_secret_jobs().await?;
            r.give_up_secret_rows().await?;
        } else {
            // Pause first, so no printer-pause logic can ever restart a batch by itself.
            // A batch paused for a printer is rewritten to `Restart`, so no printer-pause
            // logic can start it again by itself. The other reasons (a person, `Restart`,
            // too many chunk failures, a service shutdown) only a person clears, so they
            // are kept and a restart does not hide why the batch stopped.
            let stale_pause = r.state == BatchState::Paused
                && !r.setup.auto_resume
                && !matches!(
                    r.reason,
                    Some(
                        BatchPauseReason::User
                            | BatchPauseReason::Restart
                            | BatchPauseReason::Error
                            | BatchPauseReason::Shutdown
                    )
                );
            if stale_pause || r.state.after_restart(r.setup.auto_resume) != r.state {
                r.transition(BatchOp::Pause, Some(BatchPauseReason::Restart))
                    .await?;
            }
            // Still running only under `auto_resume`: a person chose ahead of time that a
            // restart continues, so the chunk jobs core held at the restart are released.
            if r.state == BatchState::Running {
                r.resume_printer_waits(false).await?;
            }
            r.sync().await?;
            if matches!(r.state, BatchState::Canceling | BatchState::Canceled) {
                r.cancel_pass().await?;
            }
        }
        Ok(r)
    }

    /// The batch id.
    pub fn id(&self) -> &BatchId {
        &self.setup.batch
    }

    /// The batch state.
    pub fn state(&self) -> BatchState {
        self.state
    }

    /// Why the batch is paused, when it is.
    pub fn pause_reason(&self) -> Option<&BatchPauseReason> {
        self.reason.as_ref()
    }

    /// Row counts of the ready rows.
    pub fn counts(&self) -> RowCounts {
        let states: Vec<RowState> = self
            .chunks
            .iter()
            .flat_map(|c| c.owned().map(|(_, s, _)| s))
            .collect();
        RowCounts::from_states(states.iter())
    }

    /// Every ready row with its state, in row order. A retried row appears once, with the
    /// state its latest chunk gives it.
    pub fn rows(&self) -> impl Iterator<Item = (u32, RowState)> + '_ {
        let mut all: Vec<(u32, RowState)> = self
            .chunks
            .iter()
            .flat_map(|c| c.owned().map(|(n, s, _)| (n, s)))
            .collect();
        all.sort_unstable_by_key(|(n, _)| *n);
        all.into_iter()
    }

    /// How many retries a row has had, or `None` for a row that is not in the batch.
    pub fn attempts(&self, row_no: u32) -> Option<u32> {
        self.chunks
            .iter()
            .flat_map(|c| c.owned())
            .find(|(n, _, _)| *n == row_no)
            .map(|(_, _, a)| a)
    }

    /// The recorded job of a chunk.
    pub fn chunk_job(&self, chunk_no: u32) -> Option<&JobId> {
        self.chunks
            .iter()
            .find(|c| c.chunk.chunk_no == chunk_no)
            .and_then(|c| c.job.as_ref())
    }

    /// Whether the batch can change no more without a person (final or finished).
    pub fn is_finished(&self) -> bool {
        self.state.is_finished()
    }

    // ---- control -------------------------------------------------------------------

    /// `Batch::pause`: stop submitting. Chunks already in core finish. Pausing a paused
    /// batch succeeds (and records the person as the reason).
    ///
    /// # Errors
    /// `InvalidState` outside `Running` and `Paused`; store errors.
    pub async fn pause(&mut self) -> Result<(), BatchError> {
        self.transition(BatchOp::Pause, Some(BatchPauseReason::User))
            .await
            .map(|_| ())
    }

    /// Pause a running batch because the service is shutting down. Chunks already in core are
    /// left to core; nothing is submitted again, and the batch stays paused after the restart
    /// until a person resumes it. A batch that is not running is left as it is.
    ///
    /// # Errors
    /// Store errors.
    pub async fn pause_for_shutdown(&mut self) -> Result<(), BatchError> {
        if self.state == BatchState::Running {
            self.transition(BatchOp::Pause, Some(BatchPauseReason::Shutdown))
                .await?;
        }
        Ok(())
    }

    /// `Batch::resume`: submit unsent chunks again. Resuming a running batch succeeds
    /// without effect (a double click is not an error).
    ///
    /// A chunk job that core holds after a printer fault (paper out, cover open, offline) is
    /// resumed too, from its first unconfirmed label, when nothing of it is doubtful: once the
    /// printer is back, core keeps such a job paused until a person says continue (resume
    /// policy `Ask`), and without this the batch only paused again beside it. A job with a
    /// doubtful label is left to [`resolve_interrupted`](Self::resolve_interrupted), which asks
    /// the person what to do with it.
    ///
    /// A chunk job that core held at a restart before it started (`Held` with reason
    /// `HostRestarted`) is released: nothing of it was sent, and this resume is the person's
    /// decision that core waits for. While an earlier chunk of the same printer still waits
    /// (paused, or held for any reason, such as a chunk cut off mid-print that expired), the
    /// held chunk stays held, so it never prints ahead of that chunk; [`drive`](Self::drive)
    /// releases it once the earlier chunk no longer waits, without a second resume.
    ///
    /// # Errors
    /// `InvalidState` outside `Running` and `Paused`; store errors; core's refusal to resume a
    /// held job (the printer is not ready yet). Then the batch state is unchanged; a job resumed
    /// before the refusal stays resumed, and the next round sees it running.
    ///
    /// Core checks only that the job is paused and the printer ready, not the doubtful range
    /// this read saw: under resume policy `Auto` a job that core resumed and that faulted again
    /// with a label unconfirmed in between could be resumed from that label (the same window as
    /// `reyin job resume`). Under the default policy `Ask` core never resumes it by itself.
    pub async fn resume(&mut self) -> Result<(), BatchError> {
        if !matches!(self.state, BatchState::Running | BatchState::Paused) {
            return Err(BatchError::InvalidState {
                op: "resume",
                state: self.state,
            });
        }
        self.resume_printer_waits(true).await?;
        if self.state == BatchState::Running {
            return Ok(());
        }
        self.transition(BatchOp::Resume, None).await?;
        self.failures = 0;
        // A job that still waits (for a person, or for the printer) must pause the batch
        // again at the next round: forgetting the notes lets `sync` see it as new. Without
        // this a second `resume` left the batch `Running` beside a paused job, and nothing
        // paused it again.
        self.noted.clear();
        Ok(())
    }

    /// Resume the live chunk jobs that core holds for a printer fault with nothing doubtful,
    /// and release those core held at a restart (see [`resume`](Self::resume)). A job core no
    /// longer knows is skipped (`sync` settles it), and so is a job the host cannot resume or
    /// release (`E_UNSUPPORTED_OPTION`: the default host can do neither): it keeps waiting and
    /// pauses the batch again, as before. With `faults` false only the restart holds are
    /// released.
    ///
    /// A restart hold is released only when no earlier chunk of its lane (its printer) still
    /// waits after this pass: otherwise core would start it as soon as that chunk stops
    /// occupying the printer (an expiry, say), ahead of the labels the person has not settled.
    async fn resume_printer_waits(&mut self, faults: bool) -> Result<(), BatchError> {
        // Lanes with a chunk that still waits, in chunk order, and those with a restart hold
        // kept behind it. The latter replaces `held_back` only when the whole pass succeeded.
        let mut waiting: BTreeSet<u32> = BTreeSet::new();
        let mut held_back: BTreeSet<u32> = BTreeSet::new();
        for i in 0..self.chunks.len() {
            let Some(job) = self.chunks[i].job else {
                continue;
            };
            if !self.chunks[i].live {
                continue;
            }
            let lane = self.chunks[i].lane.id;
            let snap = match self.host.job_snapshot(&job).await {
                Ok(s) => s,
                Err(e) if job_gone(&e) => continue,
                Err(e) => return Err(e.into()),
            };
            if snap.state == JobState::Held
                && matches!(snap.pause_reason, Some(PauseReason::HostRestarted))
            {
                if waiting.contains(&lane) {
                    held_back.insert(lane);
                    continue;
                }
                match self.host.release_job(&job).await {
                    Ok(()) => {
                        self.noted.remove(&self.chunks[i].chunk.chunk_no);
                    }
                    Err(e) if job_gone(&e) => {}
                    Err(e) if e.code == ErrorCode::EUnsupportedOption => {
                        waiting.insert(lane);
                    }
                    Err(e) => return Err(e.into()),
                }
                continue;
            }
            let still_waits = matches!(snap.state, JobState::Paused | JobState::Held);
            if !faults {
                if still_waits {
                    waiting.insert(lane);
                }
                continue;
            }
            let printer_fault = matches!(
                snap.pause_reason,
                Some(PauseReason::Printer { .. } | PauseReason::Offline)
            );
            if snap.state != JobState::Paused
                || !printer_fault
                || snap.labels_sent > snap.labels_confirmed
            {
                if still_waits {
                    waiting.insert(lane);
                }
                continue;
            }
            match self
                .host
                .resume_job(&job, ResumeFrom::FirstUnconfirmed)
                .await
            {
                Ok(()) => {
                    // Seen as new at the next round, so a job that pauses again pauses the
                    // batch again.
                    self.noted.remove(&self.chunks[i].chunk.chunk_no);
                }
                Err(e) if job_gone(&e) => {}
                Err(e) if e.code == ErrorCode::EUnsupportedOption => {
                    waiting.insert(lane);
                }
                Err(e) => return Err(e.into()),
            }
        }
        self.held_back = held_back;
        Ok(())
    }

    /// `Batch::release`: start a `Pending` batch. Releasing a running batch succeeds
    /// without effect.
    ///
    /// # Errors
    /// `InvalidState` outside `Pending` and `Running`; store errors.
    pub async fn release(&mut self) -> Result<(), BatchError> {
        if self.state == BatchState::Running {
            return Ok(());
        }
        self.transition(BatchOp::Release, None).await.map(|_| ())
    }

    /// `Batch::cancel`: stop submitting, cancel every live job and settle the rows.
    ///
    /// The state is persisted as `Canceling` first, so a restart never submits again.
    /// The batch reaches `Canceled` when every job is terminal; if a job is still
    /// ending, call [`drive`](Self::drive) until [`state`](Self::state) is `Canceled`.
    /// Repeating it is not an error.
    ///
    /// # Errors
    /// `InvalidState` from a final state other than `Canceled`; store and core errors.
    pub async fn cancel(&mut self) -> Result<(), BatchError> {
        if !matches!(self.state, BatchState::Canceling | BatchState::Canceled) {
            self.transition(BatchOp::Cancel, None).await?;
        }
        self.cancel_pass().await
    }

    /// Mark the batch `Failed` (the store or the runner failed irrecoverably).
    ///
    /// # Errors
    /// `InvalidState` from a final state; store errors.
    pub async fn fail(&mut self) -> Result<(), BatchError> {
        self.transition(BatchOp::Fail, None).await.map(|_| ())
    }

    // ---- the loop ------------------------------------------------------------------

    /// One round: read the jobs and update the rows, submit chunks while the window has
    /// room (only when `Running`), and finish the batch when nothing is left.
    ///
    /// Call it again when core reports a change, and after `resume`, `release` and
    /// `cancel`. It is safe to call at any time and after any error.
    ///
    /// # Errors
    /// Store and core errors; the runner is left consistent and a later round retries.
    pub async fn drive(&mut self) -> Result<DriveOutcome, BatchError> {
        self.sync().await?;
        let mut submitted = 0;
        match self.state {
            BatchState::Running => {
                if !self.held_back.is_empty() {
                    self.resume_printer_waits(false).await?;
                }
                submitted = self.submit_window().await?;
                self.settle().await?;
            }
            // A `Canceling` batch always runs the pass: the last job may have ended during the
            // sync above, and only the pass moves the batch on to `Canceled`.
            BatchState::Canceling => {
                self.cancel_pass().await?;
            }
            BatchState::Canceled if self.chunks.iter().any(|c| c.active() || c.live) => {
                self.cancel_pass().await?;
            }
            _ => {}
        }
        Ok(DriveOutcome {
            state: self.state,
            counts: self.counts(),
            submitted,
            in_flight: self.live_jobs(),
        })
    }

    fn live_jobs(&self) -> u32 {
        self.chunks
            .iter()
            .filter(|c| c.job.is_some() && c.live)
            .count() as u32
    }

    fn live_in_lane(&self, lane: u32) -> u32 {
        self.chunks
            .iter()
            .filter(|c| c.lane.id == lane && c.job.is_some() && c.live)
            .count() as u32
    }

    /// The lanes that own an entry that failed or is doubtful.
    pub fn failed_lanes(&self) -> BTreeSet<u32> {
        self.chunks
            .iter()
            .filter(|c| {
                c.owned()
                    .any(|(_, s, _)| matches!(s, RowState::Failed(_) | RowState::Interrupted))
            })
            .map(|c| c.lane.id)
            .collect()
    }

    /// Whether a chunk of `lane` still has something to send or wait for.
    pub fn lane_active(&self, lane: u32) -> bool {
        self.chunks
            .iter()
            .any(|c| c.lane.id == lane && (c.active() || (c.job.is_some() && c.live)))
    }

    /// The lanes that wait for a person to confirm a roll, with the media class wanted
    /// (LP-415, LP-815). Nothing is sent on such a lane until [`resume_lane`](Self::resume_lane).
    pub fn lane_holds(&self) -> Vec<Lane> {
        self.holds
            .iter()
            .map(|(&id, &media)| Lane { id, media })
            .collect()
    }

    /// Confirm the roll of a held lane: the held chunk may now be sent, and so may the ones
    /// after it that need the same media. Nothing happens for a lane that is not held.
    ///
    /// # Errors
    /// None today; the result keeps the signature of the other commands.
    pub async fn resume_lane(&mut self, lane: u32) -> Result<(), BatchError> {
        if let Some(media) = self.holds.remove(&lane) {
            self.lane_media.insert(lane, media);
        }
        Ok(())
    }

    async fn transition(
        &mut self,
        op: BatchOp,
        reason: Option<BatchPauseReason>,
    ) -> Result<BatchTransition, BatchError> {
        let t = self.state.apply(op)?;
        let new_reason = if t.to == BatchState::Paused {
            reason.or_else(|| self.reason.clone())
        } else {
            None
        };
        if t.changed() || new_reason != self.reason {
            self.store
                .set_state(&self.setup.batch, t.to, new_reason.as_ref())
                .await?;
        }
        self.state = t.to;
        self.reason = new_reason;
        if matches!(
            t.to,
            BatchState::Completed
                | BatchState::CompletedWithFailures
                | BatchState::Canceled
                | BatchState::Failed
        ) {
            self.host.run_ended(&self.setup.batch);
        }
        Ok(t)
    }

    /// Write the rows of chunk `i` that differ from `new`, then remember them.
    async fn persist_rows(&mut self, i: usize, new: Vec<RowState>) -> Result<(), BatchError> {
        let c = &self.chunks[i];
        let updates: Vec<RowUpdate> = c
            .chunk
            .rows
            .iter()
            .zip(c.rows.iter().zip(&new))
            .zip(&c.superseded)
            .filter(|((_, (old, new)), gone)| !**gone && old != new)
            .map(|((&n, (_, &s)), _)| RowUpdate::new(n, s))
            .collect();
        if !updates.is_empty() {
            self.store.mark_rows(&self.setup.batch, &updates).await?;
        }
        self.chunks[i].rows = new;
        Ok(())
    }

    async fn attach(&mut self, i: usize, job: JobId) -> Result<(), BatchError> {
        self.store
            .attach_job(&self.setup.batch, self.chunks[i].chunk.chunk_no, &job)
            .await?;
        self.chunks[i].job = Some(job);
        self.chunks[i].live = true;
        Ok(())
    }

    /// Chunks recorded without a job: ask core whether it holds one.
    async fn adopt_recorded(&mut self) -> Result<(), BatchError> {
        for i in 0..self.chunks.len() {
            if self.chunks[i].phase() == Phase::Recorded {
                let no = self.chunks[i].chunk.chunk_no;
                if let Some(job) = self.host.find_chunk_job(&self.setup.batch, no).await? {
                    self.attach(i, job).await?;
                }
            }
        }
        Ok(())
    }

    /// Read every live job, update the rows, and follow printer pauses.
    async fn sync(&mut self) -> Result<(), BatchError> {
        let origin = if matches!(self.state, BatchState::Canceling | BatchState::Canceled) {
            CancelOrigin::Batch
        } else {
            CancelOrigin::Other
        };
        let mut paused_now = false;
        let mut live: BTreeMap<usize, JobSnapshot> = BTreeMap::new();
        for i in 0..self.chunks.len() {
            let Some(job) = self.chunks[i].job else {
                continue;
            };
            if !self.chunks[i].live {
                continue;
            }
            let no = self.chunks[i].chunk.chunk_no;
            let snap = match self.host.job_snapshot(&job).await {
                Ok(s) => s,
                Err(e) if job_gone(&e) => {
                    // The outcome is unknown: doubtful rows, never a resend.
                    let new = map_active(&self.chunks[i].rows, |r| step(r, RowOp::Interrupt))?;
                    self.persist_rows(i, new).await?;
                    self.chunks[i].live = false;
                    self.noted.remove(&no);
                    self.host
                        .chunk_ended(&self.setup.batch, no, &self.chunks[i].chunk.rows);
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            let new = reconcile_chunk_rows(
                &self.chunks[i].chunk.row_copies,
                &self.chunks[i].rows,
                &snap,
                origin,
            )?;
            self.persist_rows(i, new).await?;
            if snap.state.is_terminal() {
                self.chunks[i].live = false;
                self.noted.remove(&no);
                self.host
                    .chunk_ended(&self.setup.batch, no, &self.chunks[i].chunk.rows);
            } else if snap.state == JobState::Paused {
                paused_now = true;
                if self.state == BatchState::Running && self.noted.insert(no) {
                    let reason = snap
                        .pause_reason
                        .clone()
                        .map(|reason| BatchPauseReason::Printer { reason });
                    self.transition(BatchOp::Pause, reason).await?;
                }
            } else {
                self.noted.remove(&no);
            }
            if !snap.state.is_terminal() {
                live.insert(i, snap);
            }
        }
        self.expired_lanes = live
            .iter()
            .filter(|(_, s)| expired(s))
            .map(|(i, _)| self.chunks[*i].lane.id)
            .collect();
        if !self.expired_lanes.is_empty() {
            // Core no longer resumes an expired job, but that is no sign that the printer problem
            // went away: nothing is sent by itself after it.
            paused_now = true;
            // A printer pause now says why it waits; and when nothing else can move, only a
            // person can end the batch, so it must not show as printing or offer to continue.
            let other_printer_pause = self.state == BatchState::Paused
                && matches!(
                    &self.reason,
                    Some(BatchPauseReason::Printer { reason }) if *reason != PauseReason::Expired
                );
            // A restart pause (a printer pause becomes one at recovery) would offer Continue,
            // which could move nothing.
            let restart_pause = self.state == BatchState::Paused
                && matches!(self.reason, Some(BatchPauseReason::Restart));
            let stuck =
                (self.state == BatchState::Running || restart_pause) && !self.can_go_on(&live);
            if other_printer_pause || stuck {
                let reason = BatchPauseReason::Printer {
                    reason: PauseReason::Expired,
                };
                self.transition(BatchOp::Pause, Some(reason)).await?;
            }
        }
        // The printer problem is gone: carry on. Not after an expiry: the expired job ending (a
        // cancel from elsewhere, say) proves nothing about the printer, and its unsent labels
        // leave a gap that only a person can fill, so only a person's resume lifts that pause.
        if !paused_now
            && self.state == BatchState::Paused
            && matches!(
                &self.reason,
                Some(BatchPauseReason::Printer { reason }) if *reason != PauseReason::Expired
            )
        {
            self.transition(BatchOp::Resume, None).await?;
        }
        Ok(())
    }

    /// Submit chunks in order while the window has room. Returns how many.
    async fn submit_window(&mut self) -> Result<u32, BatchError> {
        let window = u32::from(self.setup.window);
        let mut submitted = 0;
        while self.state == BatchState::Running && (self.live_jobs() as usize) < MAX_RUN_IN_FLIGHT {
            let Some(i) = self.next_sendable(window) else {
                break;
            };
            if self.submit_one(i).await? {
                submitted += 1;
                let l = self.chunks[i].lane;
                self.lane_media.insert(l.id, l.media);
            }
        }
        Ok(submitted)
    }

    /// The first chunk, in chunk order, that may be sent now: its lane has room, and its
    /// media is the one last sent on the lane or has been confirmed. The chunks of a lane
    /// are sent in order: a chunk that waits holds the later ones of its lane back.
    fn next_sendable(&mut self, window: u32) -> Option<usize> {
        let mut blocked: BTreeSet<u32> = BTreeSet::new();
        for i in 0..self.chunks.len() {
            let phase = self.chunks[i].phase();
            if !matches!(phase, Phase::Unsent | Phase::Recorded) {
                continue;
            }
            let lane = self.chunks[i].lane;
            // A restart hold kept behind a waiting chunk goes first: nothing later overtakes it.
            if blocked.contains(&lane.id)
                || self.held_back.contains(&lane.id)
                || self.expired_lanes.contains(&lane.id)
            {
                continue;
            }
            let live = self.live_in_lane(lane.id);
            if live >= window {
                blocked.insert(lane.id);
                continue;
            }
            // A chunk recorded by an earlier attempt may already be in core: it is looked up,
            // never held back for its media.
            if phase == Phase::Unsent
                && self
                    .lane_media
                    .get(&lane.id)
                    .is_some_and(|m| *m != lane.media)
            {
                blocked.insert(lane.id);
                // The roll can be changed only when the printer has nothing left to print.
                if live == 0 {
                    self.holds.insert(lane.id, lane.media);
                }
                continue;
            }
            return Some(i);
        }
        None
    }

    /// Whether anything of the batch can still move once a person resumes it, given the snapshots
    /// of its live jobs by chunk index: a job that is not held (core runs it, or a resume or a
    /// person's choice continues it), a restart hold with nothing waiting ahead of it on its
    /// printer (a resume releases it), or a chunk not sent yet that [`next_sendable`] would send.
    /// A job core holds for another reason, an expired one among them, moves no more, and
    /// nothing is sent after an expired job on its printer.
    ///
    /// [`next_sendable`]: Self::next_sendable
    pub(crate) fn can_go_on(&self, live: &BTreeMap<usize, JobSnapshot>) -> bool {
        let window = u32::from(self.setup.window);
        // As in `resume_printer_waits`: lanes with a chunk that waits, and those with a restart
        // hold kept behind it, which keeps every later chunk of the lane back; and as in `sync`,
        // lanes with an expired job.
        let mut waiting: BTreeSet<u32> = BTreeSet::new();
        let mut held_back: BTreeSet<u32> = live
            .iter()
            .filter(|(_, s)| expired(s))
            .map(|(i, _)| self.chunks[*i].lane.id)
            .collect();
        for (i, c) in self.chunks.iter().enumerate() {
            let lane = c.lane.id;
            match live.get(&i) {
                Some(s) if s.state == JobState::Held => {
                    let restart = matches!(s.pause_reason, Some(PauseReason::HostRestarted));
                    if restart && !waiting.contains(&lane) {
                        return true;
                    }
                    if restart {
                        held_back.insert(lane);
                    }
                    waiting.insert(lane);
                }
                Some(_) => return true,
                None if matches!(c.phase(), Phase::Unsent | Phase::Recorded)
                    && !held_back.contains(&lane)
                    && self.live_in_lane(lane) < window =>
                {
                    return true;
                }
                None => {}
            }
        }
        false
    }

    /// Submit chunk `i` once. Returns whether a new job was created.
    async fn submit_one(&mut self, i: usize) -> Result<bool, BatchError> {
        let batch = self.setup.batch.clone();
        let no = self.chunks[i].chunk.chunk_no;
        // Step 1: record the rows as queued, job unset.
        if self.chunks[i].phase() == Phase::Unsent {
            self.store
                .queue_chunk(&batch, no, &self.chunks[i].chunk.rows)
                .await?;
            self.chunks[i].rows.fill(RowState::Queued);
        } else if let Some(job) = self.host.find_chunk_job(&batch, no).await? {
            // Recorded by an earlier attempt that may have reached core.
            self.attach(i, job).await?;
            return Ok(false);
        }
        // Step 2: one core job.
        let result = {
            let c = &self.chunks[i].chunk;
            let sub = ChunkSubmission {
                batch: &batch,
                chunk_no: no,
                key: ChunkKey::new(&batch, no),
                rows: &c.rows,
                row_copies: &c.row_copies,
                labels: c.labels,
                render_time: self.setup.render_time,
                untrusted_values: self.setup.untrusted_values,
                contains_secrets: self.setup.contains_secrets,
            };
            self.host.submit_chunk(&sub).await
        };
        match result {
            Ok(job) => {
                // Step 3: record the job.
                self.attach(i, job).await?;
                self.failures = 0;
                Ok(true)
            }
            Err(e) => {
                // The outcome may be unknown: ask core before deciding.
                match self.host.find_chunk_job(&batch, no).await {
                    Ok(Some(job)) => {
                        self.attach(i, job).await?;
                        Ok(false)
                    }
                    Ok(None) if ambiguous(&e) => {
                        // Core may still accept the chunk: unknown, not failed. It stays
                        // recorded and is looked up first on the next attempt.
                        let _ = self
                            .transition(BatchOp::Pause, Some(BatchPauseReason::Error))
                            .await;
                        Err(e.into())
                    }
                    Ok(None) => {
                        let code = e.code;
                        let new = map_active(&self.chunks[i].rows, |r| step(r, RowOp::Fail(code)))?;
                        self.persist_rows(i, new).await?;
                        self.failures = self.failures.saturating_add(1);
                        if self.failures >= self.setup.max_consecutive_chunk_failures {
                            self.transition(BatchOp::Pause, Some(BatchPauseReason::Error))
                                .await?;
                        }
                        Ok(false)
                    }
                    Err(lookup) => {
                        // Neither sent nor known not to be sent: stop here. The chunk
                        // stays recorded and is looked up first on the next attempt.
                        let _ = self
                            .transition(BatchOp::Pause, Some(BatchPauseReason::Error))
                            .await;
                        Err(lookup.into())
                    }
                }
            }
        }
    }

    /// Finish the batch when nothing is left to send or wait for.
    async fn settle(&mut self) -> Result<(), BatchError> {
        if self.chunks.iter().any(|c| c.phase() != Phase::Settled) {
            return Ok(());
        }
        if let Some(op) = self.state.settle(&self.counts()) {
            self.transition(op, None).await?;
        }
        Ok(())
    }

    /// Cancel everything that has not ended; repeatable.
    async fn cancel_pass(&mut self) -> Result<(), BatchError> {
        let batch = self.setup.batch.clone();
        for i in 0..self.chunks.len() {
            match self.chunks[i].phase() {
                Phase::Unsent => {
                    let new = map_active(&self.chunks[i].rows, |r| step(r, RowOp::Cancel))?;
                    self.persist_rows(i, new).await?;
                }
                Phase::Recorded => {
                    let no = self.chunks[i].chunk.chunk_no;
                    match self.host.find_chunk_job(&batch, no).await? {
                        Some(job) => self.attach(i, job).await?,
                        None => {
                            let new = map_active(&self.chunks[i].rows, |r| step(r, RowOp::Cancel))?;
                            self.persist_rows(i, new).await?;
                        }
                    }
                }
                _ => {}
            }
        }
        for i in 0..self.chunks.len() {
            if let (Some(job), true) = (self.chunks[i].job, self.chunks[i].live) {
                match self.host.cancel_job(&job).await {
                    Ok(()) => {}
                    Err(e) if job_gone(&e) => {}
                    Err(e) => return Err(e.into()),
                }
            }
        }
        self.sync().await?;
        if self.state == BatchState::Canceling
            && self.chunks.iter().all(|c| c.phase() == Phase::Settled)
        {
            self.transition(BatchOp::CancelFinished, None).await?;
        }
        Ok(())
    }

    /// BAT-52: a batch with secrets cannot be resent after a restart.
    async fn give_up_secret_rows(&mut self) -> Result<(), BatchError> {
        for i in 0..self.chunks.len() {
            // The row table has no direct move from `Pending` to `Interrupted`: record
            // the queue step first, so every write is a legal single step.
            let queued = self.chunks[i]
                .rows
                .iter()
                .map(|&r| r.apply(RowOp::Queue).unwrap_or(r))
                .collect();
            self.persist_rows(i, queued).await?;
            let new = map_active(&self.chunks[i].rows, |r| step(r, RowOp::Interrupt))?;
            self.persist_rows(i, new).await?;
        }
        if self.state == BatchState::Pending {
            self.transition(BatchOp::Release, None).await?;
        } else if self.state == BatchState::Paused {
            self.transition(BatchOp::Resume, None).await?;
        }
        // The batch finishes even when a core job is still listed: a job of a secret
        // batch that outlived the process sits held (`SecretsNotRetained`) and its rows
        // are already `Interrupted`; nothing here ever sends them again.
        if let Some(op) = self.state.settle(&self.counts()) {
            self.transition(op, None).await?;
        }
        Ok(())
    }

    /// Cancel the chunk jobs a secret batch still has in core after a restart. Their values
    /// were never stored, so core holds them (`SecretsNotRetained`) and they can never print;
    /// left alone they would outlive the finished batch where no item and no Stop reaches
    /// them. Their rows are already `Interrupted` and stay so.
    async fn cancel_secret_jobs(&mut self) -> Result<(), BatchError> {
        for i in 0..self.chunks.len() {
            let Some(job) = self.chunks[i].job else {
                continue;
            };
            if !self.chunks[i].live {
                continue;
            }
            match self.host.cancel_job(&job).await {
                Ok(()) => {}
                Err(e) if job_gone(&e) => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }
}

mod retry;

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn chunk(no: u32, rows: &[u32], copies: u32) -> Chunk {
        Chunk {
            chunk_no: no,
            rows: rows.to_vec(),
            labels: rows.len() as u32 * copies,
            row_copies: vec![copies; rows.len()],
            record_bytes: 0,
        }
    }

    #[test]
    fn totals_are_checked_on_counts() {
        assert!(validate_chunks([chunk(1, &[1, 2], 2)].iter()).is_ok());
        let many: Vec<u32> = (1..=MAX_ROWS + 1).collect();
        // One absurd chunk fails on its row count before its rows are walked.
        let big = Chunk {
            labels: 1_000,
            ..chunk(1, &many, 1)
        };
        assert!(matches!(
            validate_chunks([big].iter()),
            Err(BatchError::TooLarge { what: "rows", .. })
        ));
        // Labels over the batch cap: 1,001 chunks of 1,000 labels.
        let chunks: Vec<Chunk> = (0..1_001u32)
            .map(|k| Chunk {
                chunk_no: k + 1,
                rows: vec![k + 1],
                labels: 1_000,
                row_copies: vec![1_000],
                record_bytes: 0,
            })
            .collect();
        assert!(matches!(
            validate_chunks(chunks.iter()),
            Err(BatchError::TooLarge {
                what: "physical_labels",
                ..
            })
        ));
    }

    #[test]
    fn malformed_chunks_are_refused() {
        let bad = |c: Chunk| validate_chunks([c].iter()).is_err();
        assert!(bad(chunk(0, &[1], 1)));
        assert!(bad(chunk(1, &[], 1)));
        assert!(bad(chunk(1, &[2, 1], 1)));
        assert!(bad(chunk(1, &[0], 1)));
        assert!(bad(Chunk {
            labels: 5,
            ..chunk(1, &[1], 1)
        }));
        assert!(bad(Chunk {
            row_copies: vec![],
            ..chunk(1, &[1], 1)
        }));
        // Chunk numbers and rows must keep rising across chunks.
        assert!(validate_chunks([chunk(2, &[1], 1), chunk(1, &[2], 1)].iter()).is_err());
        assert!(validate_chunks([chunk(1, &[3], 1), chunk(2, &[2], 1)].iter()).is_err());
    }
}
