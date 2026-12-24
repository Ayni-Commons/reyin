//! `retry_failed` and `resolve_interrupted` of the [`Runner`](super::Runner).
//!
//! Both are written so that a crash at any single call (a store write, a core call) leaves a
//! state from which the normal recovery and the submit-once path cannot print a label twice.
//! The order of every write is chosen for that, and each one is explained where it happens.

use std::collections::BTreeMap;

use reyin_model::ErrorCode;
use reyin_model::event::{JobState, PauseReason};

use super::{ChunkRun, Lane, Runner, expired};
use crate::limits::MAX_ROWS;
use crate::retry::{label_ends, resume_after, takes};
use crate::runner_host::job_gone;
use crate::{
    BatchError, BatchOp, BatchState, Chunk, Doubt, PlannedRow, ResumeFrom, RetryOptions,
    RetryReport, RetryScope, RowOp, RowState, RowUpdate, RunnerHost, RunnerStore, plan_chunks,
};

/// Where a candidate row sits now: its chunk, its slot, its attempts.
#[derive(Clone, Copy)]
struct Slot {
    chunk: usize,
    slot: usize,
    attempts: u32,
}

impl<S: RunnerStore, H: RunnerHost> Runner<S, H> {
    /// `Batch::retry_failed`: put the rows of a finished batch that failed into new chunks.
    ///
    /// Only a `CompletedWithFailures` batch can be retried (every job has ended); any other
    /// state is `InvalidState`. The rows taken are the `Failed` ones, and the `Interrupted`
    /// ones too with [`RetryScope::FailedAndInterrupted`], **which can print a label twice**:
    /// an interrupted row may have printed before its outcome was lost. Rows that have had
    /// `max_attempts` retries are not taken and are counted in
    /// [`RetryReport::exhausted`]. A retried row prints with **new counter values**: core
    /// allocates them when it accepts the new chunk, and the failed job's are consumed.
    ///
    /// The batch becomes `Running`; call [`drive`](Self::drive) as for a new batch (the
    /// "resume" of a retry followed by `resume`, so `resume` on the running batch is a no-op).
    /// With nothing to retry the report says so and nothing changes.
    ///
    /// Each new chunk has a number above every number ever issued, so its idempotency key
    /// (`<batch>:<number>`) is new and can never be the key of a chunk that printed or is in
    /// flight. A secret batch needs its secrets supplied again: when the host holds no values
    /// the retry is [`BatchError::NotResumable`] and nothing is written. Nothing is read
    /// from disk for it.
    ///
    /// # Errors
    /// `InvalidSpec` for `repin_now` (not supported: a restart would use the old render time);
    /// `InvalidState` outside `CompletedWithFailures`; `NotResumable` when the records are not
    /// available; `TooLarge` above a limit; store and core errors. After an error the runner
    /// is consistent: rows are `Failed` (or recorded for submission) and a later call or
    /// recovery carries on, and an attempt may have been counted for a row that was not sent.
    pub async fn retry_failed(&mut self, opts: RetryOptions) -> Result<RetryReport, BatchError> {
        if opts.repin_now {
            return Err(BatchError::InvalidSpec { field: "repin_now" });
        }
        // The state table decides, before anything is read or written.
        self.state.apply(BatchOp::Retry)?;
        // Nothing may be waiting to be sent or printed. (A job that lingers is a secret
        // batch's, parked after a restart and unable to print; it is canceled below.)
        if self.chunks.iter().any(|c| c.active()) {
            return Err(BatchError::InvalidState {
                op: BatchOp::Retry.name(),
                state: self.state,
            });
        }
        let with_interrupted = match opts.scope {
            RetryScope::Failed => false,
            RetryScope::FailedAndInterrupted => true,
        };
        let cap = u32::from(self.setup.max_attempts);

        // Count first, allocate after: the rows of a batch are bounded, and so is the count.
        let (mut eligible, mut exhausted) = (0usize, 0u32);
        for c in &self.chunks {
            for (_, state, attempts) in c.owned() {
                if takes(state, with_interrupted) {
                    if attempts >= cap {
                        exhausted += 1;
                    } else {
                        eligible += 1;
                    }
                }
            }
        }
        if eligible > MAX_ROWS as usize {
            return Err(BatchError::TooLarge {
                what: "rows",
                limit: u64::from(MAX_ROWS),
            });
        }
        if eligible == 0 {
            return Ok(RetryReport {
                retried: 0,
                exhausted,
                new_chunks: 0,
            });
        }
        let mut at: BTreeMap<u32, Slot> = BTreeMap::new();
        for (ci, c) in self.chunks.iter().enumerate() {
            let slots = c.chunk.rows.iter().zip(&c.rows).zip(&c.attempts);
            for (si, ((&n, &state), &attempts)) in slots.enumerate() {
                if c.superseded[si] || !takes(state, with_interrupted) || attempts >= cap {
                    continue;
                }
                at.insert(
                    n,
                    Slot {
                        chunk: ci,
                        slot: si,
                        attempts,
                    },
                );
            }
        }
        let batch = self.setup.batch.clone();
        let nos: Vec<u32> = at.keys().copied().collect();
        // Sizes only; a secret batch without its values is refused here, before any write.
        let info = match self.host.retry_rows(&batch, &nos).await {
            Ok(i) => i,
            Err(e) if e.code == ErrorCode::EBatchState => return Err(BatchError::NotResumable),
            Err(e) => return Err(e.into()),
        };
        if info.len() != nos.len() {
            return Err(BatchError::Store(
                "the host described a different number of rows".into(),
            ));
        }
        // Rows of one group and lane go together, in row order; a chunk never mixes groups.
        let mut new_chunks: Vec<(Chunk, Lane)> = Vec::new();
        let mut start = 0;
        while start < nos.len() {
            let class = (info[start].group, info[start].lane);
            let end = (start..nos.len())
                .find(|&k| (info[k].group, info[k].lane) != class)
                .unwrap_or(nos.len());
            let planned: Vec<PlannedRow> = (start..end)
                .map(|k| PlannedRow::new(nos[k], info[k].record_bytes).with_copies(info[k].copies))
                .collect();
            for c in plan_chunks(&planned, 1, self.setup.chunk_size)? {
                new_chunks.push((c, class.1));
            }
            start = end;
        }
        let count = u32::try_from(new_chunks.len()).map_err(|_| BatchError::TooLarge {
            what: "chunks",
            limit: u64::from(u32::MAX),
        })?;
        let first = self.next_chunk;
        // Every number of this round must exist before the first write.
        first.checked_add(count).ok_or(BatchError::TooLarge {
            what: "chunks",
            limit: u64::from(u32::MAX),
        })?;

        // A parked job of the old chunks (a secret batch after a restart) can never print
        // again, but a person could still resume it in core: end it before its rows are
        // sent again, so the only copy of a label is the new one.
        for i in 0..self.chunks.len() {
            if let (Some(job), true) = (self.chunks[i].job, self.chunks[i].live) {
                match self.host.cancel_job(&job).await {
                    Ok(()) => {}
                    Err(e) if job_gone(&e) => {}
                    Err(e) => return Err(e.into()),
                }
                self.chunks[i].live = false;
            }
        }

        // The batch runs again first. A crash right after leaves rows `Failed` in a `Running`
        // batch, which a restart pauses and a person's resume settles again; a crash right
        // before leaves a finished batch that nothing touched.
        self.transition(BatchOp::Retry, None).await?;
        self.failures = 0;

        for (k, (mut chunk, lane)) in new_chunks.into_iter().enumerate() {
            chunk.chunk_no = first + k as u32;
            let slots: Vec<Slot> = chunk.rows.iter().map(|n| at[n]).collect();
            // 1. Count the attempt, rows unchanged. Before the rows are queued, so a crash
            //    in between can only over-count (never exceed the cap).
            let updates: Vec<RowUpdate> = slots
                .iter()
                .zip(&chunk.rows)
                .map(|(s, &n)| {
                    RowUpdate::new(n, self.chunks[s.chunk].rows[s.slot])
                        .with_attempts(s.attempts + 1)
                })
                .collect();
            self.store.mark_rows(&batch, &updates).await?;
            for s in &slots {
                self.chunks[s.chunk].attempts[s.slot] = s.attempts + 1;
            }
            // 2. Record the rows as queued in the new chunk: now it is an ordinary chunk
            //    "recorded, job unset", and the submit-once path looks core up before it
            //    ever sends.
            self.store
                .queue_chunk(&batch, chunk.chunk_no, &chunk.rows)
                .await?;
            for s in &slots {
                self.chunks[s.chunk].superseded[s.slot] = true;
            }
            self.next_chunk = chunk.chunk_no + 1;
            let n = chunk.rows.len();
            self.chunks.push(ChunkRun {
                attempts: slots.iter().map(|s| s.attempts + 1).collect(),
                superseded: vec![false; n],
                rows: vec![RowState::Queued; n],
                chunk,
                job: None,
                live: false,
                lane,
            });
        }
        Ok(RetryReport {
            retried: nos.len() as u32,
            exhausted,
            new_chunks: count,
        })
    }

    /// What the doubtful labels wait for, and whether a job core no longer resumes leaves
    /// anything that can move; `None` when the batch has neither. It only reads.
    ///
    /// [`resolve_interrupted`](Self::resolve_interrupted) is refused with the same error when
    /// the choice came too late as when no label needs one, and [`resume`](Self::resume)
    /// succeeds in both cases: a caller that offers "continue" asks here first, so that it
    /// promises only labels that can still be sent.
    ///
    /// # Errors
    /// Core errors.
    pub async fn doubt(&self) -> Result<Option<Doubt>, BatchError> {
        let mut live = BTreeMap::new();
        let (mut needs_choice, mut expired_unsent) = (false, false);
        for (i, c) in self.chunks.iter().enumerate().filter(|(_, c)| c.live) {
            let Some(job) = &c.job else { continue };
            let snap = match self.host.job_snapshot(job).await {
                Ok(s) => s,
                Err(e) if job_gone(&e) => continue,
                Err(e) => return Err(e.into()),
            };
            if expired(&snap) {
                // A label in doubt: a sent label not confirmed, or one marked while core still
                // kept the job (a restart can leave the next label on the printer uncounted).
                let in_doubt = snap.labels_sent > snap.labels_confirmed
                    || c.owned().any(|(_, s, _)| s == RowState::Interrupted);
                if in_doubt {
                    return Ok(Some(Doubt::Expired));
                }
                expired_unsent = true;
            } else if snap.state == JobState::Paused
                && matches!(
                    snap.pause_reason,
                    Some(PauseReason::NeedsUser { .. } | PauseReason::HostRestarted)
                )
            {
                needs_choice = true;
            }
            if !snap.state.is_terminal() {
                live.insert(i, snap);
            }
        }
        let others = expired_unsent && self.can_go_on(&live);
        Ok(if expired_unsent && !others {
            Some(Doubt::ExpiredUnsent { others: false })
        } else if needs_choice {
            Some(Doubt::NeedsChoice)
        } else if self.counts().interrupted > 0 {
            Some(Doubt::Ended)
        } else {
            expired_unsent.then_some(Doubt::ExpiredUnsent { others: true })
        })
    }

    /// `Batch::resolve_interrupted`: tell the core jobs that wait for a person what to do with
    /// their doubtful labels.
    ///
    /// **A label can print twice.** One label of a stopped job may have printed although
    /// core could not confirm it. `FirstUnconfirmed` and `Label` send it again, so it may come
    /// out twice, with a new counter value on a label that has a counter; `Skip` never sends
    /// it again, so it may be missing and its row stays `Interrupted`. There is no default
    /// and nothing resolves by itself: `resume` does not, a restart does not, and a printer
    /// coming back does not. See [`ResumeFrom`].
    ///
    /// It applies to the live core jobs that are paused with "needs a person" and either have
    /// `Interrupted` rows or wait with an **empty** doubtful range (a job stopped before its
    /// next label was counted: label 1 when none was, or the label after the last confirmed
    /// one when a fault came between pages). Core reports such a restart as paused
    /// `HostRestarted` (never an empty `NeedsUser` range); that job is resolved the same way,
    /// and any other pause reason is left alone. Core counts a label only after the write to the
    /// printer, so after a hard stop the counter can still be short by one: the next label of
    /// such a job may already be on the printer. The only exit for an empty range is
    /// `FirstUnconfirmed`, which sends the next label. `Skip` and `Label` cannot take it,
    /// because core clamps them to the counter and they would send that label under a name
    /// that promises not to: a call with `Skip` or `Label` resolves the jobs that have
    /// `Interrupted` rows and **leaves the empty-range jobs waiting** (the batch stays
    /// `Paused` for them, nothing is sent for them). No row changes for an empty range (none
    /// is doubtful). Interrupted rows of finished jobs are not touched; they are retried with
    /// [`RetryScope::FailedAndInterrupted`]. The rows core will send again become `Queued`
    /// first (written before core is called), so a crash in between turns them back into
    /// `Interrupted` at the next reconciliation and never into `Printed`.
    ///
    /// # Errors
    /// `InvalidState` when the batch is in another state or no job is waiting for a person;
    /// `InvalidSpec { field: "from" }` when the only jobs waiting have an empty range and
    /// `from` is not `FirstUnconfirmed` (nothing is sent); `DoubtNotReady` when a job paused
    /// `HostRestarted` has labels sent that are not confirmed (core has not yet worked out the
    /// doubtful range; nothing is sent, ask again in a moment); store and core errors (the printer
    /// must be ready; nothing is sent again after a refusal, and the rows are doubtful again).
    pub async fn resolve_interrupted(&mut self, from: ResumeFrom) -> Result<(), BatchError> {
        if !matches!(self.state, BatchState::Running | BatchState::Paused) {
            return Err(BatchError::InvalidState {
                op: "resolve_interrupted",
                state: self.state,
            });
        }
        self.sync().await?;
        // Pass 1: choose the jobs. A job that waits with an empty range can take only
        // `FirstUnconfirmed`; for any other choice it is left waiting, and the call is refused
        // only when that leaves nothing to do.
        let mut todo = Vec::new();
        let mut left_waiting = false;
        for i in 0..self.chunks.len() {
            let c = &self.chunks[i];
            let Some(job) = c.job else { continue };
            if !c.live {
                continue;
            }
            let has_interrupted = c.owned().any(|(_, s, _)| s == RowState::Interrupted);
            let snap = match self.host.job_snapshot(&job).await {
                Ok(s) => s,
                // A job core no longer knows is not waiting for anyone (`sync` settles it).
                Err(e) if job_gone(&e) => continue,
                Err(e) => return Err(e.into()),
            };
            let waiting = snap.state == JobState::Paused;
            let empty_range = waiting
                && matches!(
                    snap.pause_reason,
                    Some(PauseReason::NeedsUser { doubtful_from, doubtful_to })
                        if doubtful_to < doubtful_from
                );
            // Core reports a restart with nothing doubtful as `HostRestarted` (it never builds
            // an empty `NeedsUser` range). The batch sees only confirmed labels, so it treats
            // this like an empty range: the next label may already be on the printer, and
            // only `FirstUnconfirmed` can take it.
            let host_restarted =
                waiting && matches!(snap.pause_reason, Some(PauseReason::HostRestarted));
            // A restart that cut a job off mid-print stores `HostRestarted` with labels sent
            // but not confirmed, until the printer actor polls and builds the doubtful range.
            // Resuming now could reprint a label the person never saw as doubtful, so the
            // call is refused and the person asks again once the range is known.
            if host_restarted && snap.labels_sent > snap.labels_confirmed {
                return Err(BatchError::DoubtNotReady);
            }
            let needs_user = matches!(snap.pause_reason, Some(PauseReason::NeedsUser { .. }));
            if !waiting
                || !(needs_user || host_restarted)
                || !(has_interrupted || empty_range || host_restarted)
            {
                continue;
            }
            if (host_restarted || (empty_range && !has_interrupted))
                && from != ResumeFrom::FirstUnconfirmed
            {
                left_waiting = true;
                continue;
            }
            todo.push((i, job, snap));
        }
        if todo.is_empty() && left_waiting {
            return Err(BatchError::InvalidSpec { field: "from" });
        }
        // Pass 2: record the rows, then call core.
        let mut resolved = 0u32;
        for (i, job, snap) in todo {
            let c = &self.chunks[i];
            let no = c.chunk.chunk_no;
            // The rows core will send again, a safe subset (see `resume_after`).
            let after = resume_after(from, snap.labels_confirmed);
            let ends = label_ends(&c.chunk.row_copies);
            let new: Vec<RowState> = c
                .rows
                .iter()
                .zip(&c.superseded)
                .zip(&ends)
                .map(|((&r, &gone), &end)| {
                    if !gone && r == RowState::Interrupted && end > after {
                        r.apply(RowOp::Retry)
                    } else {
                        Ok(r)
                    }
                })
                .collect::<Result<_, _>>()?;
            self.persist_rows(i, new).await?;
            if let Err(e) = self.host.resume_job(&job, from).await {
                // Core refused or could not be asked: it sends nothing. Put the rows back
                // by reading the job again (it is still paused for a person).
                let _ = self.sync().await;
                return Err(e.into());
            }
            self.noted.remove(&no);
            resolved += 1;
        }
        if resolved == 0 {
            return Err(BatchError::InvalidState {
                op: "resolve_interrupted",
                state: self.state,
            });
        }
        self.sync().await
    }
}
