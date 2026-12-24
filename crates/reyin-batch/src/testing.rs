//! In-memory doubles for the runner, with fault injection. Feature `test-util` only.
//!
//! * [`SimCore`] stands in for core: it accepts chunks as jobs, allocates counter values
//!   when it accepts a job (record major, as core does), prints labels when a test calls
//!   [`SimCore::advance`], and keeps a log of every label it printed and every submit call.
//! * [`MemStore`] stands in for the journal and refuses anything the row table forbids.
//! * [`Failpoints`] numbers every call into either double and can "crash the process" at
//!   one of them, before or after the call's effect: from then on every call fails and
//!   changes nothing, exactly as if the process had died. Tests then rebuild a runner from
//!   [`MemStore::recovered`] and the same [`SimCore`].
//!
//! Nothing here carries a cell value: the doubles see row numbers and counts only.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};

use reyin_model::event::{JobState, PauseReason};
use reyin_model::ids::JobId;
use reyin_model::{Error, ErrorCode};

use crate::{
    BatchError, BatchId, BatchPauseReason, BatchState, Chunk, ChunkSubmission, JobSnapshot,
    RecoveredBatch, RecoveredChunk, ResumeFrom, RetryRow, RowState, RowUpdate, RunnerHost,
    RunnerStore,
};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Debug, Default)]
struct Fp {
    step: usize,
    crash_at: Option<usize>,
    after_effect: bool,
    crashed: bool,
}

/// What a numbered call should do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Gate {
    Run,
    /// Crash before the effect: do nothing, fail.
    CrashBefore,
    /// Crash after the effect: do it, then fail.
    CrashAfter,
    /// The process is already dead: do nothing, fail.
    Dead,
}

/// Numbers calls and crashes at one of them. Clone it into both doubles.
#[derive(Clone, Debug, Default)]
pub struct Failpoints(Arc<Mutex<Fp>>);

impl Failpoints {
    /// No crash planned.
    pub fn new() -> Self {
        Self::default()
    }

    /// Crash at call number `step` (1-based), before or after that call's effect.
    pub fn crash_at(&self, step: usize, after_effect: bool) {
        let mut f = lock(&self.0);
        f.crash_at = Some(step);
        f.after_effect = after_effect;
    }

    /// Calls made so far.
    pub fn steps(&self) -> usize {
        lock(&self.0).step
    }

    /// Whether the planned crash happened.
    pub fn crashed(&self) -> bool {
        lock(&self.0).crashed
    }

    /// A new process: calls work again; no crash is planned; numbering restarts.
    pub fn revive(&self) {
        *lock(&self.0) = Fp::default();
    }

    fn gate(&self) -> Gate {
        let mut f = lock(&self.0);
        if f.crashed {
            return Gate::Dead;
        }
        f.step += 1;
        if f.crash_at == Some(f.step) {
            f.crashed = true;
            return if f.after_effect {
                Gate::CrashAfter
            } else {
                Gate::CrashBefore
            };
        }
        Gate::Run
    }
}

fn crash_error() -> Error {
    Error::new(ErrorCode::EInternal, "simulated crash")
}

fn crash_store() -> BatchError {
    BatchError::Store("simulated crash".into())
}

/// One label core printed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PrintedLabel {
    /// The chunk's number.
    pub chunk_no: u32,
    /// The row's number.
    pub row_no: u32,
    /// Which copy of the row (0-based).
    pub copy: u32,
    /// The counter value printed on it.
    pub counter: i64,
}

#[derive(Debug)]
struct SimJob {
    id: JobId,
    chunk_no: u32,
    rows: Vec<u32>,
    row_copies: Vec<u32>,
    labels: u32,
    counters: Vec<i64>,
    state: JobState,
    confirmed: u32,
    /// Labels sent to the printer (at least `confirmed`; above it after a lost acknowledgement).
    sent: u32,
    pause: Option<PauseReason>,
    error: Option<ErrorCode>,
}

#[derive(Debug)]
struct Core {
    jobs: Vec<SimJob>,
    submits: BTreeMap<u32, u32>,
    printed: Vec<PrintedLabel>,
    next_counter: i64,
    reject: VecDeque<ErrorCode>,
    reject_chunks: BTreeMap<u32, ErrorCode>,
    copies_seen: BTreeMap<u32, u32>,
    records_available: bool,
    resumes: Vec<(u32, ResumeFrom)>,
    releases: Vec<u32>,
    reject_resume: Option<ErrorCode>,
    lookup_fails: u32,
    ack_lost: u32,
    next_id: u128,
}

/// A stand-in for core. See the [module documentation](self).
#[derive(Clone, Debug)]
pub struct SimCore {
    core: Arc<Mutex<Core>>,
    fp: Failpoints,
}

impl SimCore {
    /// A core whose counter starts at `start`.
    pub fn new(fp: Failpoints, start: i64) -> Self {
        Self {
            core: Arc::new(Mutex::new(Core {
                jobs: Vec::new(),
                submits: BTreeMap::new(),
                printed: Vec::new(),
                next_counter: start,
                reject: VecDeque::new(),
                reject_chunks: BTreeMap::new(),
                copies_seen: BTreeMap::new(),
                records_available: true,
                resumes: Vec::new(),
                releases: Vec::new(),
                reject_resume: None,
                lookup_fails: 0,
                ack_lost: 0,
                next_id: 1,
            })),
            fp,
        }
    }

    /// Print up to `labels` labels of the first job that has not ended. A job paused for
    /// any reason blocks the queue; a held job does not (it waits aside, as in core).
    /// Returns the labels printed.
    pub fn advance(&self, labels: u32) -> u32 {
        let mut c = lock(&self.core);
        let c = &mut *c;
        let mut done = 0;
        while done < labels {
            let Some(j) = c
                .jobs
                .iter_mut()
                .find(|j| !j.state.is_terminal() && j.state != JobState::Held)
            else {
                break;
            };
            if j.state == JobState::Paused {
                break;
            }
            j.state = JobState::Processing;
            let idx = j.confirmed as usize;
            let (mut end, mut found) = (0u32, None);
            for (k, &n) in j.row_copies.iter().enumerate() {
                if idx < (end + n) as usize {
                    found = Some((k, idx as u32 - end));
                    break;
                }
                end += n;
            }
            let Some((k, copy)) = found else {
                j.state = JobState::Completed;
                continue;
            };
            c.printed.push(PrintedLabel {
                chunk_no: j.chunk_no,
                row_no: j.rows[k],
                copy,
                counter: j.counters[idx],
            });
            j.confirmed += 1;
            j.sent = j.sent.max(j.confirmed);
            done += 1;
            if j.confirmed == j.labels {
                j.state = JobState::Completed;
            }
        }
        done
    }

    /// Run every job to the end.
    pub fn run_all(&self) {
        while self.advance(1_000) > 0 {}
    }

    /// Pause the job of a chunk for a reason (the job keeps what it confirmed).
    pub fn pause_job(&self, chunk_no: u32, reason: PauseReason) {
        let mut c = lock(&self.core);
        if let Some(j) = c.jobs.iter_mut().find(|j| j.chunk_no == chunk_no) {
            j.state = JobState::Paused;
            j.pause = Some(reason);
        }
    }

    /// Resume a paused job; it continues after its confirmed labels.
    pub fn resume_job(&self, chunk_no: u32) {
        let mut c = lock(&self.core);
        if let Some(j) = c.jobs.iter_mut().find(|j| j.chunk_no == chunk_no) {
            j.state = JobState::Processing;
            j.pause = None;
        }
    }

    /// Core restarted: the job in progress, if any, needs a person for its next label.
    pub fn restart_with_doubt(&self) {
        let mut c = lock(&self.core);
        if let Some(j) = c
            .jobs
            .iter_mut()
            .find(|j| j.state == JobState::Processing && j.confirmed > 0)
        {
            let next = j.confirmed + 1;
            j.state = JobState::Paused;
            j.pause = Some(PauseReason::NeedsUser {
                doubtful_from: next,
                doubtful_to: next,
            });
        }
    }

    /// Core restarted before the first label of a chunk was counted: the job waits for a
    /// person, paused `HostRestarted` as core reports it when nothing is doubtful, and nothing has
    /// printed.
    pub fn restart_before_first_label(&self, chunk_no: u32) {
        let mut c = lock(&self.core);
        if let Some(j) = c
            .jobs
            .iter_mut()
            .find(|j| j.chunk_no == chunk_no && j.confirmed == 0 && !j.state.is_terminal())
        {
            j.state = JobState::Paused;
            j.pause = Some(PauseReason::HostRestarted);
        }
    }

    /// Core restarted while a label of the chunk was on its way: the job is paused
    /// `HostRestarted` with one label sent that is not confirmed, and the printer actor has
    /// not yet polled, so no doubtful range is built.
    pub fn restart_mid_print(&self, chunk_no: u32) {
        let mut c = lock(&self.core);
        if let Some(j) = c
            .jobs
            .iter_mut()
            .find(|j| j.chunk_no == chunk_no && !j.state.is_terminal())
        {
            j.sent = j.confirmed + 1;
            j.state = JobState::Paused;
            j.pause = Some(PauseReason::HostRestarted);
        }
    }

    /// The printer actor's first poll: a `HostRestarted` job with labels sent but not
    /// confirmed becomes `NeedsUser` with that doubtful range.
    pub fn actor_polls(&self, chunk_no: u32) {
        let mut c = lock(&self.core);
        if let Some(j) = c.jobs.iter_mut().find(|j| {
            j.chunk_no == chunk_no
                && j.state == JobState::Paused
                && j.pause == Some(PauseReason::HostRestarted)
                && j.sent > j.confirmed
        }) {
            j.pause = Some(PauseReason::NeedsUser {
                doubtful_from: j.confirmed + 1,
                doubtful_to: j.sent,
            });
        }
    }

    /// Core restarted: every job still waiting to start is held `HostRestarted` until it is
    /// released, as core's start-up recovery does.
    pub fn hold_pending_at_restart(&self) {
        let mut c = lock(&self.core);
        for j in c.jobs.iter_mut().filter(|j| j.state == JobState::Pending) {
            j.state = JobState::Held;
            j.pause = Some(PauseReason::HostRestarted);
        }
    }

    /// The paused job of a chunk ran past its expiry: it is held `Expired`, and so is every
    /// chunk job still pending, as core does for the jobs of the same batch at the same
    /// printer. The printer is then free for other jobs.
    ///
    /// This double is one printer (see [`Self::advance`]: a paused job blocks every job), so
    /// it holds the pending chunks of every lane. Core holds only those at the expired job's
    /// printer and goes on printing the others: a test whose other lane still has a pending
    /// chunk at the expiry needs printers modelled here first, or it checks behaviour core
    /// never has.
    pub fn expire(&self, chunk_no: u32) {
        let mut c = lock(&self.core);
        let found = c
            .jobs
            .iter()
            .any(|j| j.chunk_no == chunk_no && j.state == JobState::Paused);
        if !found {
            return;
        }
        for j in c.jobs.iter_mut().filter(|j| {
            (j.chunk_no == chunk_no && j.state == JobState::Paused) || j.state == JobState::Pending
        }) {
            j.state = JobState::Held;
            j.pause = Some(PauseReason::Expired);
        }
    }

    /// The chunks whose held job was released, in call order.
    pub fn releases(&self) -> Vec<u32> {
        lock(&self.core).releases.clone()
    }

    /// Make every submission of chunk `chunk_no` fail with `code` until
    /// [`accept_all_chunks`](Self::accept_all_chunks) (no job is created).
    pub fn reject_chunk(&self, chunk_no: u32, code: ErrorCode) {
        lock(&self.core).reject_chunks.insert(chunk_no, code);
    }

    /// Stop refusing chunks set by [`reject_chunk`](Self::reject_chunk).
    pub fn accept_all_chunks(&self) {
        lock(&self.core).reject_chunks.clear();
    }

    /// The job of a chunk ends `Failed` with `code`, keeping what it confirmed.
    pub fn fail_job(&self, chunk_no: u32, code: ErrorCode) {
        let mut c = lock(&self.core);
        if let Some(j) = c.jobs.iter_mut().find(|j| j.chunk_no == chunk_no) {
            j.state = JobState::Failed;
            j.error = Some(code);
        }
    }

    /// Core forgets the job of a chunk (`E_JOB_NOT_FOUND` from then on).
    pub fn lose_job(&self, chunk_no: u32) {
        lock(&self.core).jobs.retain(|j| j.chunk_no != chunk_no);
    }

    /// The last printed label of the job of a chunk loses its acknowledgement: it printed
    /// (it is in [`printed`](Self::printed)) but core never confirmed it, and the job pauses
    /// waiting for a person with that label as the doubtful range.
    pub fn doubt_last_label(&self, chunk_no: u32) {
        let mut c = lock(&self.core);
        if let Some(j) = c
            .jobs
            .iter_mut()
            .find(|j| j.chunk_no == chunk_no && j.confirmed > 0 && !j.state.is_terminal())
        {
            j.sent = j.confirmed;
            j.confirmed -= 1;
            j.state = JobState::Paused;
            j.pause = Some(PauseReason::NeedsUser {
                doubtful_from: j.confirmed + 1,
                doubtful_to: j.sent,
            });
        }
    }

    /// Whether the host still holds the values of the rows it was given (`false`: a batch
    /// with secrets after a restart, whose values are gone).
    pub fn set_records_available(&self, available: bool) {
        lock(&self.core).records_available = available;
    }

    /// The `resume_job` calls that reached the sim, by chunk.
    pub fn resumes(&self) -> Vec<(u32, ResumeFrom)> {
        lock(&self.core).resumes.clone()
    }

    /// Make every later `resume_job` fail with `code` (the printer is not ready, say); the job
    /// stays paused.
    pub fn reject_resumes(&self, code: ErrorCode) {
        lock(&self.core).reject_resume = Some(code);
    }

    /// Make the next `n` submissions fail with `code` (no job is created).
    pub fn reject_next_submits(&self, n: usize, code: ErrorCode) {
        lock(&self.core).reject.extend(std::iter::repeat_n(code, n));
    }

    /// The next `n` submissions create their job but return an error (a lost reply).
    pub fn lose_next_submit_replies(&self, n: u32) {
        lock(&self.core).ack_lost = n;
    }

    /// Make the next `n` lookups by origin fail.
    pub fn fail_next_lookups(&self, n: u32) {
        lock(&self.core).lookup_fails = n;
    }

    /// Every label printed so far, in order.
    pub fn printed(&self) -> Vec<PrintedLabel> {
        lock(&self.core).printed.clone()
    }

    /// How many times a chunk was submitted (calls that reached core).
    pub fn submit_calls(&self, chunk_no: u32) -> u32 {
        lock(&self.core)
            .submits
            .get(&chunk_no)
            .copied()
            .unwrap_or(0)
    }

    /// Jobs core holds.
    pub fn jobs(&self) -> usize {
        lock(&self.core).jobs.len()
    }

    /// The state of the job of a chunk.
    pub fn job_state(&self, chunk_no: u32) -> Option<JobState> {
        lock(&self.core)
            .jobs
            .iter()
            .find(|j| j.chunk_no == chunk_no)
            .map(|j| j.state)
    }
}

impl RunnerHost for SimCore {
    async fn submit_chunk(&self, s: &ChunkSubmission<'_>) -> Result<JobId, Error> {
        let gate = self.fp.gate();
        if matches!(gate, Gate::CrashBefore | Gate::Dead) {
            return Err(crash_error());
        }
        let mut c = lock(&self.core);
        *c.submits.entry(s.chunk_no).or_insert(0) += 1;
        // What a real host holds: the rows' copies, known even when core refuses the chunk.
        for (&n, &k) in s.rows.iter().zip(s.row_copies) {
            c.copies_seen.insert(n, k);
        }
        if let Some(code) = c.reject_chunks.get(&s.chunk_no).copied() {
            return Err(Error::new(code, "rejected"));
        }
        if let Some(code) = c.reject.pop_front() {
            return Err(Error::new(code, "rejected"));
        }
        let start = c.next_counter;
        c.next_counter += i64::from(s.labels);
        let id = JobId(ulid::Ulid(c.next_id));
        c.next_id += 1;
        c.jobs.push(SimJob {
            id,
            chunk_no: s.chunk_no,
            rows: s.rows.to_vec(),
            row_copies: s.row_copies.to_vec(),
            labels: s.labels,
            counters: (0..i64::from(s.labels)).map(|k| start + k).collect(),
            state: JobState::Pending,
            confirmed: 0,
            sent: 0,
            pause: None,
            error: None,
        });
        if gate == Gate::CrashAfter {
            return Err(crash_error());
        }
        if c.ack_lost > 0 {
            c.ack_lost -= 1;
            return Err(Error::new(ErrorCode::ETransportTimeout, "reply lost"));
        }
        Ok(id)
    }

    async fn find_chunk_job(&self, _: &BatchId, chunk_no: u32) -> Result<Option<JobId>, Error> {
        if matches!(
            self.fp.gate(),
            Gate::CrashBefore | Gate::Dead | Gate::CrashAfter
        ) {
            return Err(crash_error());
        }
        let mut c = lock(&self.core);
        if c.lookup_fails > 0 {
            c.lookup_fails -= 1;
            return Err(Error::retryable(ErrorCode::EJournal, "lookup failed"));
        }
        Ok(c.jobs.iter().find(|j| j.chunk_no == chunk_no).map(|j| j.id))
    }

    async fn job_snapshot(&self, job: &JobId) -> Result<JobSnapshot, Error> {
        if matches!(
            self.fp.gate(),
            Gate::CrashBefore | Gate::Dead | Gate::CrashAfter
        ) {
            return Err(crash_error());
        }
        let c = lock(&self.core);
        let j = c
            .jobs
            .iter()
            .find(|j| j.id == *job)
            .ok_or_else(|| Error::new(ErrorCode::EJobNotFound, "no such job"))?;
        Ok(JobSnapshot {
            state: j.state,
            pause_reason: j.pause.clone(),
            labels_confirmed: j.confirmed,
            labels_sent: j.sent,
            error: j.error,
        })
    }

    async fn cancel_job(&self, job: &JobId) -> Result<(), Error> {
        let gate = self.fp.gate();
        if matches!(gate, Gate::CrashBefore | Gate::Dead) {
            return Err(crash_error());
        }
        {
            let mut c = lock(&self.core);
            let j = c
                .jobs
                .iter_mut()
                .find(|j| j.id == *job)
                .ok_or_else(|| Error::new(ErrorCode::EJobNotFound, "no such job"))?;
            if !j.state.is_terminal() {
                j.state = JobState::Canceled;
            }
        }
        if gate == Gate::CrashAfter {
            return Err(crash_error());
        }
        Ok(())
    }

    async fn resume_job(&self, job: &JobId, from: ResumeFrom) -> Result<(), Error> {
        let gate = self.fp.gate();
        if matches!(gate, Gate::CrashBefore | Gate::Dead) {
            return Err(crash_error());
        }
        {
            let mut c = lock(&self.core);
            let c = &mut *c;
            if let Some(code) = c.reject_resume {
                return Err(Error::new(code, "core refused the resume"));
            }
            let j = c
                .jobs
                .iter_mut()
                .find(|j| j.id == *job)
                .ok_or_else(|| Error::new(ErrorCode::EJobNotFound, "no such job"))?;
            if j.state != JobState::Paused
                || !matches!(
                    j.pause,
                    Some(
                        PauseReason::NeedsUser { .. }
                            | PauseReason::HostRestarted
                            | PauseReason::Printer { .. }
                            | PauseReason::Offline
                    )
                )
            {
                return Err(Error::new(ErrorCode::EJobNotFound, "the job is not paused"));
            }
            // Core's rule: restart at the label chosen, between what is confirmed and what
            // was sent.
            let label = match from {
                ResumeFrom::FirstUnconfirmed => j.confirmed,
                ResumeFrom::Label(n) => n.saturating_sub(1).clamp(j.confirmed, j.sent),
                ResumeFrom::Skip => j.sent,
            };
            j.confirmed = label;
            j.state = JobState::Processing;
            j.pause = None;
            c.resumes.push((j.chunk_no, from));
        }
        if gate == Gate::CrashAfter {
            return Err(crash_error());
        }
        Ok(())
    }

    async fn release_job(&self, job: &JobId) -> Result<(), Error> {
        let gate = self.fp.gate();
        if matches!(gate, Gate::CrashBefore | Gate::Dead) {
            return Err(crash_error());
        }
        {
            let mut c = lock(&self.core);
            let c = &mut *c;
            let j = c
                .jobs
                .iter_mut()
                .find(|j| j.id == *job)
                .ok_or_else(|| Error::new(ErrorCode::EJobNotFound, "no such job"))?;
            if j.state != JobState::Held {
                return Err(Error::new(ErrorCode::EJobNotFound, "the job is not held"));
            }
            j.state = JobState::Pending;
            j.pause = None;
            c.releases.push(j.chunk_no);
        }
        if gate == Gate::CrashAfter {
            return Err(crash_error());
        }
        Ok(())
    }

    async fn retry_rows(&self, _: &BatchId, rows: &[u32]) -> Result<Vec<RetryRow>, Error> {
        if matches!(
            self.fp.gate(),
            Gate::CrashBefore | Gate::Dead | Gate::CrashAfter
        ) {
            return Err(crash_error());
        }
        let c = lock(&self.core);
        if !c.records_available {
            return Err(Error::new(
                ErrorCode::EBatchState,
                "the records of this batch are not available",
            ));
        }
        // A row never sent has one copy in the sim (a real host reads it from its records).
        Ok(rows
            .iter()
            .map(|n| RetryRow::new(c.copies_seen.get(n).copied().unwrap_or(1), 10))
            .collect())
    }
}

#[derive(Debug)]
struct Journal {
    state: BatchState,
    reason: Option<BatchPauseReason>,
    rows: BTreeMap<u32, RowState>,
    /// The chunk each row is in now (a retry moves it).
    row_chunk: BTreeMap<u32, u32>,
    attempts: BTreeMap<u32, u32>,
    /// Labels each row owns, for the chunks a retry makes.
    copies: BTreeMap<u32, u32>,
    last_chunk: u32,
    /// A pack journal: a chunk number below the mark is fine while nothing carries it.
    out_of_order: bool,
    jobs: BTreeMap<u32, JobId>,
    queued: BTreeMap<u32, Vec<u32>>,
    writes: usize,
}

/// A stand-in for the batch journal. It refuses illegal row moves and a second job for a
/// chunk, so a runner bug shows up as a store error.
#[derive(Clone, Debug)]
pub struct MemStore {
    j: Arc<Mutex<Journal>>,
    fp: Failpoints,
}

impl MemStore {
    /// A journal for a batch just created: every row of `chunks` is `Pending`.
    pub fn new(fp: Failpoints, state: BatchState, chunks: &[Chunk]) -> Self {
        let rows = chunks
            .iter()
            .flat_map(|c| c.rows.iter().map(|&n| (n, RowState::Pending)))
            .collect();
        let copies = chunks
            .iter()
            .flat_map(|c| c.rows.iter().copied().zip(c.row_copies.iter().copied()))
            .collect();
        Self {
            j: Arc::new(Mutex::new(Journal {
                state,
                reason: None,
                rows,
                row_chunk: BTreeMap::new(),
                attempts: BTreeMap::new(),
                copies,
                last_chunk: 0,
                out_of_order: false,
                jobs: BTreeMap::new(),
                queued: BTreeMap::new(),
                writes: 0,
            })),
            fp,
        }
    }

    /// Behave like the journal of a pack run: chunks of different printers are recorded out
    /// of number order, each number still only once.
    #[must_use]
    pub fn pack_journal(self) -> Self {
        lock(&self.j).out_of_order = true;
        self
    }

    /// The journaled batch state.
    pub fn state(&self) -> BatchState {
        lock(&self.j).state
    }

    /// The journaled pause reason.
    pub fn pause_reason(&self) -> Option<BatchPauseReason> {
        lock(&self.j).reason.clone()
    }

    /// The journaled state of a row.
    pub fn row(&self, row_no: u32) -> Option<RowState> {
        lock(&self.j).rows.get(&row_no).copied()
    }

    /// Every journaled row state, by row number.
    pub fn rows(&self) -> BTreeMap<u32, RowState> {
        lock(&self.j).rows.clone()
    }

    /// The journaled job of a chunk.
    pub fn job(&self, chunk_no: u32) -> Option<JobId> {
        lock(&self.j).jobs.get(&chunk_no).copied()
    }

    /// The journaled attempts of a row.
    pub fn attempts(&self, row_no: u32) -> u32 {
        lock(&self.j).attempts.get(&row_no).copied().unwrap_or(0)
    }

    /// The highest chunk number the journal issued.
    pub fn last_chunk(&self) -> u32 {
        lock(&self.j).last_chunk
    }

    /// Writes that reached the journal.
    pub fn writes(&self) -> usize {
        lock(&self.j).writes
    }

    /// What a restarted service would load: the journaled state with `chunks` (rebuilt by
    /// the planner from the stored snapshot), then the chunks that retries made, rebuilt from
    /// the rows the journal holds in a chunk above the planned ones.
    pub fn recovered(&self, chunks: &[Chunk]) -> RecoveredBatch {
        let j = lock(&self.j);
        let planned_last = chunks.iter().map(|c| c.chunk_no).max().unwrap_or(0);
        let mut out: Vec<RecoveredChunk> = chunks
            .iter()
            .map(|c| {
                // A row a retry took over keeps its later chunk's state and job.
                let gone: Vec<bool> = c
                    .rows
                    .iter()
                    .map(|n| j.row_chunk.get(n).is_some_and(|k| *k != c.chunk_no))
                    .collect();
                let any_left = gone.iter().any(|g| !g);
                RecoveredChunk::new(
                    c.clone(),
                    j.jobs.get(&c.chunk_no).copied().filter(|_| any_left),
                    c.rows.iter().map(|n| j.rows[n]).collect(),
                )
                .with_attempts(
                    c.rows
                        .iter()
                        .map(|n| j.attempts.get(n).copied().unwrap_or(0))
                        .collect(),
                )
                .with_superseded(gone)
            })
            .collect();
        let mut groups: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
        for (&n, &k) in &j.row_chunk {
            if k > planned_last {
                groups.entry(k).or_default().push(n);
            }
        }
        for (no, rows) in groups {
            let row_copies: Vec<u32> = rows.iter().map(|n| j.copies[n]).collect();
            let chunk = Chunk {
                chunk_no: no,
                labels: row_copies.iter().sum(),
                row_copies,
                record_bytes: 0,
                rows: rows.clone(),
            };
            out.push(
                RecoveredChunk::new(
                    chunk,
                    j.jobs.get(&no).copied(),
                    rows.iter().map(|n| j.rows[n]).collect(),
                )
                .with_attempts(
                    rows.iter()
                        .map(|n| j.attempts.get(n).copied().unwrap_or(0))
                        .collect(),
                )
                .from_retry(),
            );
        }
        RecoveredBatch::new(j.state, j.reason.clone(), out).with_last_chunk(j.last_chunk)
    }

    fn gate(&self) -> Gate {
        self.fp.gate()
    }
}

impl RunnerStore for MemStore {
    async fn set_state(
        &self,
        _: &BatchId,
        state: BatchState,
        reason: Option<&BatchPauseReason>,
    ) -> Result<(), BatchError> {
        let gate = self.gate();
        if matches!(gate, Gate::CrashBefore | Gate::Dead) {
            return Err(crash_store());
        }
        {
            let mut j = lock(&self.j);
            j.state = state;
            j.reason = reason.cloned();
            j.writes += 1;
        }
        if gate == Gate::CrashAfter {
            return Err(crash_store());
        }
        Ok(())
    }

    async fn queue_chunk(
        &self,
        _: &BatchId,
        chunk_no: u32,
        rows: &[u32],
    ) -> Result<(), BatchError> {
        let gate = self.gate();
        if matches!(gate, Gate::CrashBefore | Gate::Dead) {
            return Err(crash_store());
        }
        {
            let mut j = lock(&self.j);
            // Like core: a number is issued once, and only rows that were never sent or
            // ended without printing can be queued.
            let carried = j
                .rows
                .iter()
                .any(|(n, _)| j.row_chunk.get(n) == Some(&chunk_no));
            let below_ok = j.out_of_order && !carried;
            if (chunk_no <= j.last_chunk && !below_ok) || j.jobs.contains_key(&chunk_no) {
                return Err(BatchError::Store("chunk numbers are never reused".into()));
            }
            for n in rows {
                match j.rows.get(n) {
                    Some(RowState::Pending | RowState::Failed(_) | RowState::Interrupted) => {}
                    _ => return Err(BatchError::Store("row cannot be queued".into())),
                }
            }
            for n in rows {
                j.rows.insert(*n, RowState::Queued);
                j.row_chunk.insert(*n, chunk_no);
            }
            j.last_chunk = j.last_chunk.max(chunk_no);
            j.queued.insert(chunk_no, rows.to_vec());
            j.writes += 1;
        }
        if gate == Gate::CrashAfter {
            return Err(crash_store());
        }
        Ok(())
    }

    async fn attach_job(&self, _: &BatchId, chunk_no: u32, job: &JobId) -> Result<(), BatchError> {
        let gate = self.gate();
        if matches!(gate, Gate::CrashBefore | Gate::Dead) {
            return Err(crash_store());
        }
        {
            let mut j = lock(&self.j);
            match j.jobs.get(&chunk_no) {
                Some(old) if old != job => {
                    return Err(BatchError::Store("chunk already has a job".into()));
                }
                _ => {}
            }
            j.jobs.insert(chunk_no, *job);
            j.writes += 1;
        }
        if gate == Gate::CrashAfter {
            return Err(crash_store());
        }
        Ok(())
    }

    async fn mark_rows(&self, _: &BatchId, updates: &[RowUpdate]) -> Result<(), BatchError> {
        let gate = self.gate();
        if matches!(gate, Gate::CrashBefore | Gate::Dead) {
            return Err(crash_store());
        }
        if updates.len() > 1_000 {
            return Err(BatchError::Store("too many rows in one call".into()));
        }
        {
            let mut j = lock(&self.j);
            // All or nothing, like one transaction.
            for u in updates {
                let old = j.rows.get(&u.row_no).copied();
                match old {
                    Some(o) if o == u.state || o.can_move_to(u.state) => {}
                    _ => return Err(BatchError::Store("illegal row change".into())),
                }
            }
            for u in updates {
                j.rows.insert(u.row_no, u.state);
                if let Some(a) = u.attempts {
                    j.attempts.insert(u.row_no, a);
                }
            }
            j.writes += 1;
        }
        if gate == Gate::CrashAfter {
            return Err(crash_store());
        }
        Ok(())
    }
}
