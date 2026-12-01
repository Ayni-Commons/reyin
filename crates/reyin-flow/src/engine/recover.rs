//! Restart recovery, retention and history views (spec sections 6.6 and 7).
//!
//! After a process death the store holds the claim, the run row, the write-ahead attempt
//! rows and the resume context (the table `flow_run_context` of the design). `recover`
//! decides, run by run, between four outcomes, always on the side of doing nothing:
//!
//! * **resume**: the run has a readable context, nothing in it is behind the step rows and
//!   the first unfinished step either never started or is idempotent (it carries a batch key
//!   or an idempotency key, so doing it again with the same keys cannot do it twice). The run
//!   goes back to the queue with the stored outputs of the finished steps and the same keys;
//! * **interrupt**: anything else that is not clearly safe. The audit row `needs_decision`
//!   (with a fixed code that says why) is written first, then the state `Interrupted`. A
//!   person decides. A run with **no stored context** is always interrupted: it is never
//!   resumed with a null payload and never started over;
//! * **fail**: the flow revision the run started with is gone (`Failed`, `Internal`);
//! * **leave**: a run that is already `Interrupted` waits for a person and is only counted.
//!
//! A store error leaves the run untouched and counts it as `deferred`; calling `recover`
//! again later picks it up (the call is idempotent and skips runs the engine already holds).

use std::sync::Arc;

use serde_json::{Map, Value};

use super::FlowEngine;
use super::intake::{SlotArgs, build_slot, enqueue, reserve};
use super::state::{ClaimGuard, Hold, MAX_ATTEMPT_ROWS, RunSlot, Shared, lock};
use crate::error::FlowError;
use crate::limits;
use crate::model::{FlowDef, OnError};
use crate::ports::{
    Actor, AuditEvent, AuditKind, BatchRef, FailureCode, PruneCutoffs, PruneReport, RunContext,
    RunFailure, RunFilter, RunId, RunInfo, RunState, StepInfo, StepState, StoreError, Timestamp,
    payload_cost,
};

/// What `recover` did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct RecoveryReport {
    /// Runs put back in the queue.
    pub resumed: usize,
    /// Runs now `Interrupted` and waiting for a person.
    pub interrupted: usize,
    /// Runs ended `Failed` because their flow revision is gone.
    pub failed: usize,
    /// Runs that were already `Interrupted` before this call.
    pub waiting: usize,
    /// Runs left untouched for now (the store or the queue had no room); call again.
    pub deferred: usize,
}

/// What a person decided for an `Interrupted` run ([`FlowEngine::resolve_run`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Decision {
    /// Do the unfinished step again with the same keys. An attempt whose outcome is unknown
    /// stays in the history as an interrupted attempt (counted as failed, never as done);
    /// the step key is reused, so a print step finds the batch it made the first time.
    Retry,
    /// Leave the unfinished step undone and go on with the next one.
    Skip,
}

impl Decision {
    /// The fixed word of the audit row.
    const fn code(self) -> &'static str {
        match self {
            Self::Retry => "retry",
            Self::Skip => "skip",
        }
    }
}

/// What `prune` did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct PruneOutcome {
    /// Rows the store removed.
    pub store: PruneReport,
    /// Runs cancelled because nobody confirmed them in time.
    pub cancelled_unconfirmed: usize,
    /// `Interrupted` runs ended `Failed` because nobody decided within 24 hours; their stored
    /// context was deleted with them.
    pub failed_unresolved: usize,
}

enum Outcome {
    Resumed,
    Interrupted,
    Failed,
    Deferred,
}

/// The context a resuming engine reads back (see `runner::context_of`).
struct Envelope {
    root: String,
    vars: Map<String, Value>,
    scrubbed: bool,
    prints: u32,
    committed: u32,
    batches: Vec<String>,
    source: String,
    topic: String,
    received: Timestamp,
    bucket: Option<String>,
    connection: bool,
}

fn envelope(ctx: &RunContext) -> Option<Envelope> {
    let v = ctx.vars.as_object()?;
    let origin = v.get("origin")?.as_object()?;
    let count = |k: &str| u32::try_from(v.get(k)?.as_u64()?).ok();
    Some(Envelope {
        root: v.get("idem_root")?.as_str()?.to_owned(),
        vars: v.get("vars")?.as_object()?.clone(),
        scrubbed: !v.get("scrubbed")?.as_array()?.is_empty(),
        prints: count("prints")?,
        committed: count("committed")?,
        batches: v
            .get("batches")?
            .as_array()?
            .iter()
            .map(|b| b.as_str().map(str::to_owned))
            .collect::<Option<_>>()?,
        source: origin.get("source")?.as_str()?.to_owned(),
        topic: origin.get("topic")?.as_str()?.to_owned(),
        received: Timestamp::from_millis(origin.get("received_ms")?.as_i64()?),
        bucket: match origin.get("bucket")? {
            Value::Null => None,
            b => Some(b.as_str()?.to_owned()),
        },
        connection: origin.get("connection")?.as_bool()?,
    })
}

/// Why a run cannot be resumed on its own. Fixed words; they go in the audit row.
#[derive(Clone, Copy)]
enum Stop {
    NoContext,
    BadContext,
    ConfirmationLost,
    FlowChanged,
    ScrubbedOutput,
    ContextBehind,
    EndedUnrecorded,
    UnknownOutcome,
}

impl Stop {
    const fn code(self) -> &'static str {
        match self {
            Self::NoContext => "no_context",
            Self::BadContext => "bad_context",
            Self::ConfirmationLost => "confirmation_lost",
            Self::FlowChanged => "flow_changed",
            Self::ScrubbedOutput => "scrubbed_output",
            Self::ContextBehind => "context_behind",
            Self::EndedUnrecorded => "ended_unrecorded",
            Self::UnknownOutcome => "unknown_outcome",
        }
    }
}

/// The steps of the stored run, in the order of the definition; a step the store has no
/// row for is pending.
fn merged_steps(def: &FlowDef, info: &RunInfo) -> Vec<StepInfo> {
    def.steps
        .iter()
        .map(|d| {
            info.steps
                .iter()
                .find(|s| s.id == d.id)
                .cloned()
                .unwrap_or_else(|| StepInfo::new(d.id.clone(), StepState::Pending))
        })
        .collect()
}

fn unfinished(s: StepState) -> bool {
    matches!(
        s,
        StepState::Pending | StepState::Running | StepState::Interrupted
    )
}

impl FlowEngine {
    /// Brings runs the store holds back under the engine's control after a restart (spec
    /// section 6.6). See the module documentation for the four outcomes. Call it once at
    /// start, after the stores and the print layer have recovered, and again when it
    /// reported `deferred` runs. Runs the engine already holds are skipped, and so are runs it
    /// let go of after the store refused for good: only a new engine takes those up.
    ///
    /// Nothing is ever started over: a run resumes only at its first unfinished step, and
    /// only when that step never started or is idempotent.
    ///
    /// # Errors
    ///
    /// [`FlowError::Store`] for a store failure that is not transient; [`FlowError::Draining`]
    /// after [`FlowEngine::close`].
    pub async fn recover(&self) -> Result<RecoveryReport, FlowError> {
        let sh = &self.sh;
        if lock(&sh.state).closed {
            return Err(FlowError::Draining);
        }
        let mut rep = RecoveryReport::default();
        for id in sh.runs.unfinished().await? {
            // Hold the run while it is looked at: an intake call that has claimed it but not
            // yet enqueued it (a `Queued` run with no context) is not an abandoned run.
            let Some(_guard) = ClaimGuard::try_new(sh, &id) else {
                continue;
            };
            {
                let st = lock(&sh.state);
                if st.live.contains_key(&id) || st.dead.contains(&id) {
                    continue;
                }
            }
            let Some(info) = sh.runs.get_run(&id).await? else {
                continue;
            };
            if info.state == RunState::Interrupted {
                rep.waiting += 1;
                continue;
            }
            if info.state.is_terminal() {
                continue;
            }
            match self.recover_one(&info).await {
                Ok(Outcome::Resumed) => rep.resumed += 1,
                Ok(Outcome::Interrupted) => rep.interrupted += 1,
                Ok(Outcome::Failed) => rep.failed += 1,
                Ok(Outcome::Deferred) => rep.deferred += 1,
                Err(e) if e.is_transient() => rep.deferred += 1,
                Err(e) => return Err(e.into()),
            }
        }
        Ok(rep)
    }

    async fn recover_one(&self, info: &RunInfo) -> Result<Outcome, StoreError> {
        let sh = &self.sh;
        let Some(sf) = sh.flows.get(&info.flow, Some(info.revision)).await? else {
            // Say why before the state changes: a person looking at the failed run finds it.
            let mut e = sh.row(AuditKind::RunRecovered, Actor::System);
            e.flow = Some(info.flow.clone());
            e.run = Some(info.id.clone());
            e.revision = Some(info.revision);
            e.detail = Some("revision_gone");
            sh.audit_durable(e).await?;
            let end = RunFailure::new(None, FailureCode::Internal);
            return match sh
                .runs
                .finish_run(
                    &info.id,
                    RunState::Failed,
                    Some(end),
                    0,
                    Vec::new(),
                    sh.now(),
                )
                .await
            {
                Ok(()) | Err(StoreError::Conflict) => Ok(Outcome::Failed),
                Err(e) => Err(e),
            };
        };
        match self
            .plan_resume(info, &sf.def, sf.definition_hash, None)
            .await?
        {
            Err(stop) => {
                interrupt(sh, info, stop).await?;
                Ok(Outcome::Interrupted)
            }
            Ok(slot) => {
                let Some(slot) = slot else {
                    return Ok(Outcome::Deferred);
                };
                let mut e = sh.row(AuditKind::RunRecovered, Actor::System);
                e.flow = Some(slot.flow.clone());
                e.run = Some(slot.id.clone());
                e.revision = Some(info.revision);
                e.detail = Some("resumed");
                sh.audit_durable(e).await?;
                if enqueue(sh, &slot) {
                    Ok(Outcome::Resumed)
                } else {
                    Ok(Outcome::Deferred)
                }
            }
        }
    }

    /// Checks every condition for a safe resume and builds the slot. `Ok(Err(stop))` means
    /// the run must be interrupted; `Ok(Ok(None))` means there was no room now.
    #[allow(clippy::too_many_lines)]
    async fn plan_resume(
        &self,
        info: &RunInfo,
        def: &FlowDef,
        hash: [u8; 32],
        decided: Option<Decision>,
    ) -> Result<Result<Option<Arc<RunSlot>>, Stop>, StoreError> {
        let sh = &self.sh;
        if hash != info.definition_hash {
            return Ok(Err(Stop::FlowChanged));
        }
        if info.state == RunState::AwaitingConfirmation {
            // The cap, the planned count and the quarantine that parked the run lived in
            // memory. Nothing a person confirmed or a cap allowed carries over.
            return Ok(Err(Stop::ConfirmationLost));
        }
        let Some(ctx) = sh.runs.load_context(&info.id).await? else {
            return Ok(Err(Stop::NoContext));
        };
        if ctx.check().is_err() {
            return Ok(Err(Stop::BadContext));
        }
        let Some(env) = envelope(&ctx) else {
            return Ok(Err(Stop::BadContext));
        };
        let Some(outputs) = ctx.outputs.as_object() else {
            return Ok(Err(Stop::BadContext));
        };
        if env.scrubbed {
            // A stored output the scrubber had to change is never reused.
            return Ok(Err(Stop::ScrubbedOutput));
        }
        let steps = merged_steps(def, info);
        let mut first: Option<usize> = None;
        for (i, (st, d)) in steps.iter().zip(&def.steps).enumerate() {
            match st.state {
                StepState::Succeeded if !outputs.contains_key(st.id.as_str()) => {
                    // The step row is ahead of the context: a later step could read a
                    // value that is not there.
                    return Ok(Err(Stop::ContextBehind));
                }
                StepState::Failed if d.on_error.unwrap_or(OnError::Stop) == OnError::Stop => {
                    return Ok(Err(Stop::EndedUnrecorded));
                }
                StepState::Cancelled => return Ok(Err(Stop::EndedUnrecorded)),
                StepState::Skipped
                    if st.skipped_reason == Some(crate::ports::SkipReason::RunStopped) =>
                {
                    return Ok(Err(Stop::EndedUnrecorded));
                }
                s if unfinished(s) => {
                    first.get_or_insert(i);
                }
                _ if first.is_some() => {
                    // A finished step after an unfinished one: not a state we wrote.
                    return Ok(Err(Stop::BadContext));
                }
                _ => {}
            }
        }
        let cursor = first.unwrap_or(steps.len());
        let mut in_flight = None;
        if let (Some(st), Some(d)) = (steps.get(cursor), def.steps.get(cursor)) {
            // A person who decides (retry or skip) takes the unknown outcome on herself: the
            // check that protects an unattended resume does not apply.
            if decided.is_none()
                && !st.attempts.is_empty()
                && info.mode == crate::ports::RunMode::Live
            {
                // An attempt was written ahead and its answer never recorded: the outcome
                // is unknown. Only a step that can be done again with the same keys goes on.
                let idempotent = sh
                    .actions
                    .get(d.action.kind)
                    .map(|e| d.idempotent.unwrap_or(e.defaults().idempotent));
                if idempotent != Some(true) {
                    return Ok(Err(Stop::UnknownOutcome));
                }
            }
            in_flight = st
                .attempts
                .last()
                .filter(|a| a.ended_at.is_none() && decided.is_none())
                .map(|a| a.n);
        }
        let cost = payload_cost(&ctx.payload, limits::MAX_EVENT_PAYLOAD_BYTES).unwrap_or(0);
        let Some(mut resv) = reserve(sh, cost) else {
            return Ok(Ok(None));
        };
        let built = build_slot(
            sh,
            SlotArgs {
                id: info.id.clone(),
                def: Arc::new(def.clone()),
                mode: info.mode,
                actor: info.actor.clone(),
                root: env.root.clone(),
                payload: ctx.payload.clone(),
                source: env.source.clone(),
                bucket_source: env.bucket.clone(),
                is_connection: env.connection,
                topic: env.topic.clone(),
                received_at: env.received,
                created_at: info.created_at,
                bytes: resv.take_bytes(),
            },
        );
        let Ok(slot) = built else {
            return Ok(Err(Stop::BadContext));
        };
        {
            let mut p = lock(&slot.prog);
            for (k, v) in &env.vars {
                if p.cx.set_var(k, v.clone()).is_err() {
                    return Ok(Err(Stop::BadContext));
                }
                p.vars.insert(k.clone(), v.clone());
            }
            for (k, v) in outputs {
                if p.cx.set_step_output(k, v.clone()).is_err() {
                    return Ok(Err(Stop::BadContext));
                }
                p.outputs.insert(k.to_string(), v.clone());
            }
            p.steps = steps;
            p.cursor = cursor;
            p.prints = env.prints;
            p.committed = env.committed;
            p.batches = env.batches.iter().map(|b| BatchRef::new(b)).collect();
            p.in_flight = in_flight;
            p.started = false;
        }
        Ok(Ok(Some(slot)))
    }

    /// A person's decision for an `Interrupted` run (spec section 6.6: retry, skip step; the
    /// third choice, abandon, is [`FlowEngine::cancel`]'s counterpart in the host layer).
    ///
    /// The run is rebuilt from its stored context exactly as [`FlowEngine::recover`] would,
    /// except that the unknown outcome of the interrupted step is the person's to take:
    ///
    /// * [`Decision::Retry`] runs the first unfinished step again with the **same keys** (the
    ///   idempotency key and the batch key derive from the run and the step only), so a print
    ///   step finds the batch it made the first time and a conflicting request is refused. The
    ///   interrupted attempt row stays, ended, as history; the retry has its own attempt budget.
    /// * [`Decision::Skip`] marks the step skipped and goes on with the next one.
    ///
    /// Order, for a crash at any point: the audit row `decision_recorded` first (no row, no
    /// effect); for a skip the step row; then the run state `Queued`; then the queue. A crash
    /// before the state change leaves the run `Interrupted`; after it, `recover` takes the
    /// run and (for a step that may have run and is not idempotent) interrupts it again.
    ///
    /// # Errors
    ///
    /// [`FlowError::Forbidden`] for `Actor::System`; [`FlowError::Draining`] after
    /// [`FlowEngine::close`]; [`FlowError::Paused`] while the pause is on;
    /// [`FlowError::UnknownRun`]; [`FlowError::NotInterrupted`]; [`FlowError::NotResumable`]
    /// (no usable context or flow: abandon the run); [`FlowError::Quarantined`] while the
    /// run's connection is quarantined; [`FlowError::Busy`] when the engine has no room or
    /// another call holds the run; [`FlowError::Store`].
    pub async fn resolve_run(
        &self,
        run: &RunId,
        decision: Decision,
        actor: Actor,
    ) -> Result<(), FlowError> {
        super::caps::require_local(&actor)?;
        let sh = &self.sh;
        {
            let st = lock(&sh.state);
            if st.closed {
                return Err(FlowError::Draining);
            }
            if st.paused {
                return Err(FlowError::Paused);
            }
        }
        let Some(_guard) = ClaimGuard::try_new(sh, run) else {
            return Err(FlowError::Busy { retry_after: None });
        };
        if lock(&sh.state).live.contains_key(run) {
            return Err(FlowError::NotInterrupted);
        }
        let info = sh.runs.get_run(run).await?.ok_or(FlowError::UnknownRun)?;
        if info.state != RunState::Interrupted {
            return Err(FlowError::NotInterrupted);
        }
        let sf = sh
            .flows
            .get(&info.flow, Some(info.revision))
            .await?
            .ok_or(FlowError::NotResumable)?;
        let slot = match self
            .plan_resume(&info, &sf.def, sf.definition_hash, Some(decision))
            .await?
        {
            Err(_) => return Err(FlowError::NotResumable),
            Ok(None) => return Err(FlowError::Busy { retry_after: None }),
            Ok(Some(slot)) => slot,
        };
        {
            let st = lock(&sh.state);
            let quarantined = slot.source_is_connection
                && slot
                    .source
                    .as_ref()
                    .is_some_and(|s| st.quarantined.contains(s));
            if quarantined {
                return Err(FlowError::Quarantined);
            }
        }
        // The step the decision is about, and the change to its row.
        let skipped_row = {
            let mut p = lock(&slot.prog);
            let i = p.cursor;
            if i >= p.steps.len() {
                return Err(FlowError::NotResumable);
            }
            match decision {
                Decision::Retry => {
                    let now = sh.now();
                    if let Some(a) = p.steps[i].attempts.last_mut()
                        && a.ended_at.is_none()
                    {
                        a.ended_at = Some(now);
                    }
                    let keep = MAX_ATTEMPT_ROWS - 1;
                    let rows = p.steps[i].attempts.len();
                    if rows > keep {
                        p.steps[i].attempts.drain(..rows - keep);
                    }
                    let base = p.steps[i].attempts.len();
                    p.attempt_base = Some((i, base));
                    p.dirty_steps.insert(i);
                    None
                }
                Decision::Skip => {
                    // A skip by a person is stored as the reason the schema already has;
                    // the audit row says who decided.
                    p.steps[i].state = StepState::Skipped;
                    p.steps[i].skipped_reason = Some(crate::ports::SkipReason::OnErrorSkip);
                    p.cursor = i + 1;
                    Some(p.steps[i].clone())
                }
            }
        };
        let mut e = sh.row(AuditKind::DecisionRecorded, actor);
        e.flow = Some(info.flow.clone());
        e.run = Some(info.id.clone());
        e.revision = Some(info.revision);
        e.detail = Some(decision.code());
        // A safety record: without its row nothing happens.
        sh.audit_durable(e).await?;
        if let Some(step) = skipped_row {
            sh.runs.update_step(&info.id, step).await?;
        }
        sh.runs
            .set_run_state(&info.id, RunState::Queued, sh.now())
            .await?;
        if enqueue(sh, &slot) {
            Ok(())
        } else {
            Err(FlowError::Busy { retry_after: None })
        }
    }

    /// Ends an `Interrupted` run nobody can or will continue (the third choice of a person,
    /// beside [`Decision::Retry`] and [`Decision::Skip`]): audit `run_cancelled` (`abandoned`),
    /// then the run is `Cancelled` and its stored context is deleted. Its batches are not
    /// touched.
    ///
    /// It holds the run exactly as [`FlowEngine::resolve_run`] does, so the two never act on
    /// one run at once: whichever comes second finds the run busy or no longer interrupted.
    ///
    /// # Errors
    ///
    /// [`FlowError::UnknownRun`]; [`FlowError::NotInterrupted`] when the run is not
    /// `Interrupted` (or the engine holds it); [`FlowError::Busy`] while another call holds
    /// the run; [`FlowError::Store`].
    pub async fn abandon_run(&self, run: &RunId, actor: Actor) -> Result<(), FlowError> {
        let sh = &self.sh;
        let Some(_guard) = ClaimGuard::try_new(sh, run) else {
            return Err(FlowError::Busy { retry_after: None });
        };
        if lock(&sh.state).live.contains_key(run) {
            return Err(FlowError::NotInterrupted);
        }
        let info = sh.runs.get_run(run).await?.ok_or(FlowError::UnknownRun)?;
        if info.state != RunState::Interrupted {
            return Err(FlowError::NotInterrupted);
        }
        let mut e = sh.row(AuditKind::RunCancelled, actor);
        e.flow = Some(info.flow.clone());
        e.run = Some(info.id.clone());
        e.revision = Some(info.revision);
        e.detail = Some("abandoned");
        // The audit row comes first: without it the run is not ended.
        sh.audit_durable(e).await?;
        let end = RunFailure::new(None, FailureCode::Cancelled);
        match sh
            .runs
            .finish_run(
                &info.id,
                RunState::Cancelled,
                Some(end),
                info.prints,
                info.batches.clone(),
                sh.now(),
            )
            .await
        {
            Ok(()) => Ok(()),
            Err(StoreError::Conflict) => Err(FlowError::NotInterrupted),
            Err(e) => Err(e.into()),
        }
    }

    /// Applies retention (spec section 7.3): removes old history, dedupe claims, audit rows
    /// and ledger rows (at most 10,000 rows per call), and cancels runs that waited for a
    /// confirmation longer than 24 hours. Call it on a timer and after every `recover`. It is
    /// idempotent; a run that is not finished is never removed.
    ///
    /// # Errors
    ///
    /// [`FlowError::Store`].
    pub async fn prune(&self) -> Result<PruneOutcome, FlowError> {
        let sh = &self.sh;
        let r = &sh.cfg.retention;
        let now = sh.now();
        let hours = |h: u32| std::time::Duration::from_secs(u64::from(h) * 3600);
        let days = |d: u32| hours(d * 24);
        let cut = PruneCutoffs::new()
            .claims_before(now.saturating_sub(days(r.claim_days)))
            .applied_before(now.saturating_sub(days(r.applied_days)))
            .runs_before(now.saturating_sub(days(r.run_days)))
            .keep_runs_per_flow(r.runs_per_flow as usize)
            .dry_runs_before(now.saturating_sub(hours(r.dry_run_hours)))
            .audit_before(now.saturating_sub(days(r.audit_days)))
            .keep_audit_per_flow(limits::KEEP_AUDIT_PER_FLOW)
            .ledger_before(now.saturating_sub(hours(r.ledger_hours)));
        let store = sh.runs.prune(cut).await?;
        if store.runs > 0 {
            let mut e = sh.row(AuditKind::HistoryPurged, Actor::System);
            e.detail = Some("retention");
            sh.audit_durable(e).await?;
        }
        let stale_before = now.saturating_sub(hours(r.confirm_hours));
        // A run `Interrupted` for 24 hours with nobody deciding is ended, and its stored
        // context (buyer data) goes with it. Its dedupe claim stays: claims last at least
        // two days and the store never prunes a claim whose run is not finished.
        let mut expired = 0;
        let waiting = sh
            .runs
            .list_runs(&RunFilter::new().state(RunState::Interrupted))
            .await?;
        for info in waiting.iter().filter(|i| i.state_at < stale_before) {
            let Some(_guard) = ClaimGuard::try_new(sh, &info.id) else {
                continue;
            };
            if lock(&sh.state).live.contains_key(&info.id) {
                continue;
            }
            let mut e = sh.row(AuditKind::DecisionExpired, Actor::System);
            e.flow = Some(info.flow.clone());
            e.run = Some(info.id.clone());
            e.revision = Some(info.revision);
            e.detail = Some("interrupted_24h");
            sh.audit_durable(e).await?;
            let end = RunFailure::new(None, FailureCode::DecisionExpired);
            match sh
                .runs
                .finish_run(&info.id, RunState::Failed, Some(end), 0, Vec::new(), now)
                .await
            {
                Ok(()) => expired += 1,
                Err(StoreError::Conflict) => {}
                Err(e) => return Err(e.into()),
            }
        }
        let stale: Vec<RunId> = {
            let st = lock(&sh.state);
            st.parked
                .iter()
                .filter_map(|id| st.live.get(id))
                .filter(|s| *lock(&s.hold) == Some(Hold::Cap))
                .filter(|s| lock(&s.parked_at).is_some_and(|t| t < stale_before))
                .map(|s| s.id.clone())
                .collect()
        };
        let mut cancelled = 0;
        for id in stale {
            if self.cancel(&id, Actor::System).await.is_ok() {
                cancelled += 1;
            }
        }
        Ok(PruneOutcome {
            store,
            cancelled_unconfirmed: cancelled,
            failed_unresolved: expired,
        })
    }

    /// Run records, newest first. A record holds ids, times, states and redacted excerpts;
    /// the resume context is not part of it and cannot be read through this call.
    ///
    /// # Errors
    ///
    /// [`FlowError::Store`].
    pub async fn history(&self, filter: &RunFilter) -> Result<Vec<RunInfo>, FlowError> {
        Ok(self.sh.runs.list_runs(filter).await?)
    }
}

/// Writes `needs_decision` (the reason is a fixed code), then moves the run to `Interrupted`.
/// The audit row comes first: a person looking at an interrupted run finds the reason.
async fn interrupt(sh: &Arc<Shared>, info: &RunInfo, stop: Stop) -> Result<(), StoreError> {
    let mut e: AuditEvent = sh.row(AuditKind::NeedsDecision, Actor::System);
    e.flow = Some(info.flow.clone());
    e.run = Some(info.id.clone());
    e.revision = Some(info.revision);
    e.detail = Some(stop.code());
    sh.audit_durable(e).await?;
    match sh
        .runs
        .set_run_state(&info.id, RunState::Interrupted, sh.now())
        .await
    {
        // Ended by someone else meanwhile: the store is right.
        Ok(()) | Err(StoreError::Conflict) => Ok(()),
        Err(e) => Err(e),
    }
}

#[allow(dead_code)]
fn _unused(_: &RunSlot) {}
