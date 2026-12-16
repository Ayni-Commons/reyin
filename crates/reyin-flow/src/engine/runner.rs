//! Running one claimed run: steps, attempts, retries, timeouts, cancellation.
//!
//! # Why a dropped future is safe
//!
//! Everything the run needs to continue lives in its [`RunSlot`] (`Progress`), never in the
//! future that drives it. A worker holds a [`Lease`]; dropping the future drops the lease,
//! which puts the slot back at the front of the queue. The order of work around each host
//! call is the same everywhere:
//!
//! 1. change `Progress` (in memory, synchronously, no lock across an `await`);
//! 2. flush what changed to the store (`update_step`, `save_context`);
//! 3. only then call the executor, with `Progress::in_flight` set just before the call
//!    and cleared in the same synchronous block that records the answer.
//!
//! So a future dropped while an executor call is in flight leaves `in_flight` set. The
//! next worker treats that as an **unknown outcome**: an idempotent step (the print kinds
//! carry a batch key; an HTTP request carries an idempotency key or an idempotent method)
//! is tried again with the same keys, any other step ends the run `Interrupted` with the
//! audit event `needs_decision`. Nothing is ever resent blindly.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use super::backoff::RetryPlan;
use super::caps::{Block, Take};
use super::keys::idem_key;
use super::race::{AttemptEnd, WaitEnd, race_attempt, race_wait};
use super::state::{
    Ending, Hold, Lease, MAX_ATTEMPT_ROWS, Progress, Reservation, RunSlot, Shared, lock,
};
use crate::lang::{Context, EvalError, evaluate, resolve_mapping_row, resolve_params};
use crate::limits;
use crate::model::{ActionKind, FlowDef, OnError, StepDef};
use crate::path::Path;
use crate::ports::{
    ActionError, ActionErrorCode, ActionExecutor, ActionOutput, Actor, AttemptInfo, AttemptOutcome,
    AuditEvent, AuditKind, BatchKey, CancelSource, FailureCode, LedgerWindow, RunContext,
    RunFailure, RunMode, RunState, SkipReason, StepContext, StepInfo, StepState, StoreError,
    Timestamp, payload_fits,
};

/// Tries of one store call before the run is handed back to the queue.
const STORE_TRIES: u32 = 8;

/// Why a worker stopped without finishing the run.
pub(crate) enum Halt {
    /// The store stayed unavailable; the run goes back to the queue.
    Park,
    /// The store refused for good; the engine lets go of the run (the store's state is
    /// what a later recovery sees).
    Dead(StoreError),
}

type R<T> = Result<T, Halt>;

fn halt(e: StoreError) -> Halt {
    if e.is_transient() {
        Halt::Park
    } else {
        Halt::Dead(e)
    }
}

/// Calls a store method, trying again with a growing wait while the error is transient.
macro_rules! durable {
    ($sh:expr, $call:expr) => {{
        let mut tries: u32 = 0;
        loop {
            match $call.await {
                Ok(v) => break Ok(v),
                Err(e) if e.is_transient() && tries + 1 < STORE_TRIES => {
                    let wait =
                        Duration::from_millis(250_u64 << tries.min(8)).min(Duration::from_secs(60));
                    tries += 1;
                    $sh.clock.sleep(wait).await;
                }
                Err(e) => break Err(halt(e)),
            }
        }
    }};
}

/// How a worker's turn with a run ended.
pub(crate) enum Out {
    /// The run is terminal and stored.
    Finished,
    /// The run waits for a person (a print cap would be exceeded).
    Parked,
    /// The run ended `Interrupted`: a person decides.
    Interrupted,
    /// The run is `Queued` again and waits for its source bucket.
    Deferred,
}

enum StepEnd {
    Next,
    End(Ending),
    Interrupt,
    Await,
    /// Not before this long from now: the bucket is empty for longer than the run clock.
    Defer(Duration),
}

/// Runs the lease's run until it ends, parks or the store gives up.
pub(crate) async fn run_lease(lease: Lease) {
    let sh = Arc::clone(&lease.sh);
    let slot = Arc::clone(&lease.slot);
    match drive(&sh, &slot).await {
        Ok(Out::Finished | Out::Interrupted) => {
            sh.retire(&slot);
            lease.release(false);
        }
        Ok(Out::Parked) => {
            slot.settled.send_replace(true);
            lease.release(true);
            // A resume or a release that came between the hold and the parking found
            // nothing to move: look again now that the run is in the parked set.
            let _ = release_if_resolved(&sh, &slot).await;
        }
        // Dropping the lease puts the run back at the front of the queue.
        Ok(Out::Deferred) => drop(lease),
        Err(Halt::Park) => drop(lease),
        Err(Halt::Dead(e)) => {
            if e == (StoreError::Invalid {
                what: "run context",
            }) {
                // The context outgrew its limit: end the run instead of leaving it.
                lock(&slot.prog).dirty_ctx = false;
                let end = Ending {
                    state: RunState::Failed,
                    failure: Some(RunFailure::new(None, FailureCode::OutputTooLarge)),
                };
                let _ = finish(&sh, &slot, end).await;
            }
            lock(&sh.state).dead.insert(slot.id.clone());
            sh.retire(&slot);
            lease.release(false);
        }
    }
}

async fn drive(sh: &Arc<Shared>, slot: &Arc<RunSlot>) -> R<Out> {
    if lock(&slot.prog).finished {
        return Ok(Out::Finished);
    }
    begin(sh, slot).await?;
    let ending = lock(&slot.prog).ending.clone();
    if let Some(end) = ending {
        return finish(sh, slot, end).await;
    }
    loop {
        if slot.cancel.token().is_cancelled() {
            return finish(sh, slot, cancelled_ending(slot)).await;
        }
        if remaining(sh, slot).is_zero() {
            return finish(sh, slot, timed_out(None)).await;
        }
        let i = {
            let p = lock(&slot.prog);
            p.cursor
        };
        if i >= slot.def.steps.len() {
            let end = Ending {
                state: RunState::Succeeded,
                failure: None,
            };
            return finish(sh, slot, end).await;
        }
        match exec_step(sh, slot, i).await? {
            StepEnd::Next => {}
            StepEnd::End(end) => return finish(sh, slot, end).await,
            StepEnd::Interrupt => {
                interrupt(sh, slot).await?;
                return Ok(Out::Interrupted);
            }
            StepEnd::Defer(d) => {
                {
                    // The run clock restarts when the run is picked up again.
                    let mut p = lock(&slot.prog);
                    p.started = false;
                    p.deadline = None;
                }
                *lock(&slot.not_before) = Some(sh.clock.monotonic().saturating_add(d));
                durable!(
                    sh,
                    sh.runs.set_run_state(&slot.id, RunState::Queued, sh.now())
                )?;
                return Ok(Out::Deferred);
            }
            StepEnd::Await => {
                durable!(
                    sh,
                    sh.runs
                        .set_run_state(&slot.id, RunState::AwaitingConfirmation, sh.now())
                )?;
                return Ok(Out::Parked);
            }
        }
    }
}

fn cancelled_ending(slot: &RunSlot) -> Ending {
    let step = {
        let p = lock(&slot.prog);
        slot.def.steps.get(p.cursor).map(|s| s.id.clone())
    };
    Ending {
        state: RunState::Cancelled,
        failure: Some(RunFailure::new(step, FailureCode::Cancelled)),
    }
}

fn timed_out(step: Option<crate::ids::StepId>) -> Ending {
    Ending {
        state: RunState::TimedOut,
        failure: Some(RunFailure::new(step, FailureCode::Timeout)),
    }
}

/// The time left before the run deadline (the deadline counts from the first start and
/// does not move when a run is picked up again).
fn remaining(sh: &Shared, slot: &RunSlot) -> Duration {
    let p = lock(&slot.prog);
    p.deadline
        .map_or(slot.run_timeout, |d| d.saturating_sub(sh.clock.monotonic()))
}

async fn begin(sh: &Arc<Shared>, slot: &Arc<RunSlot>) -> R<()> {
    *lock(&slot.not_before) = None;
    // The resume context (the payload) is stored BEFORE the run is marked `Running`, so a
    // `Running` run without a stored context can only come from a store that lost it.
    flush(sh, slot).await?;
    let started = lock(&slot.prog).started;
    if !started {
        durable!(
            sh,
            sh.runs.set_run_state(&slot.id, RunState::Running, sh.now())
        )?;
        let mut p = lock(&slot.prog);
        p.started = true;
        if p.deadline.is_none() {
            p.deadline = Some(sh.clock.monotonic().saturating_add(slot.run_timeout));
        }
    }
    Ok(())
}

/// Writes what changed since the last flush: step rows, then the resume context. A dirty
/// mark is cleared only after its write succeeded, so a dropped or failed flush is simply
/// repeated.
async fn flush(sh: &Arc<Shared>, slot: &Arc<RunSlot>) -> R<()> {
    loop {
        let next = {
            let p = lock(&slot.prog);
            p.dirty_steps
                .iter()
                .next()
                .map(|&i| (i, p.steps[i].clone()))
        };
        let Some((i, step)) = next else { break };
        durable!(sh, sh.runs.update_step(&slot.id, step.clone()))?;
        lock(&slot.prog).dirty_steps.remove(&i);
    }
    let ctx = {
        let p = lock(&slot.prog);
        p.dirty_ctx.then(|| context_of(slot, &p))
    };
    if let Some(ctx) = ctx {
        // Over the context limits the run ends instead of looping on a refused write.
        if ctx.check().is_err() {
            return Err(Halt::Dead(StoreError::Invalid {
                what: "run context",
            }));
        }
        durable!(sh, sh.runs.save_context(&slot.id, ctx.clone()))?;
        lock(&slot.prog).dirty_ctx = false;
    }
    Ok(())
}

/// The resume context: the trigger payload, the variables with the idempotency root, and
/// the scrubbed step outputs. `vars` is an envelope (`vars`, `idem_root`, `scrubbed`): a
/// resuming engine needs the root to rebuild the same keys, and the names of the steps
/// whose stored output the scrubber had to change (such an output is never reused).
fn context_of(slot: &RunSlot, p: &Progress) -> RunContext {
    let vars: Map<String, Value> = p.vars.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let scrubbed: Vec<&str> = p.scrubbed.iter().map(String::as_str).collect();
    let outputs: Map<String, Value> = p
        .outputs
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let payload = Path::parse("trigger.payload")
        .and_then(|path| p.cx.json(&path).cloned())
        .unwrap_or(Value::Null);
    let batches: Vec<&str> = p.batches.iter().map(|b| b.batch.as_str()).collect();
    RunContext::new(
        payload,
        json!({
            "vars": vars,
            "idem_root": slot.root,
            "scrubbed": scrubbed,
            "prints": p.prints,
            "committed": p.committed,
            "batches": batches,
            "origin": {
                "source": slot.trigger_source,
                "topic": slot.topic,
                "received_ms": slot.received_at.as_millis(),
                "bucket": slot.source,
                "connection": slot.source_is_connection,
            },
        }),
        Value::Object(outputs),
    )
}

/// Decides the end of a run, stores it and releases the in-memory run.
async fn finish(sh: &Arc<Shared>, slot: &Arc<RunSlot>, end: Ending) -> R<Out> {
    {
        let mut p = lock(&slot.prog);
        if p.ending.is_none() {
            p.ending = Some(end.clone());
        }
        let i0 = p.cursor;
        for i in i0..p.steps.len() {
            if p.steps[i].state == StepState::Pending {
                p.steps[i].state = StepState::Skipped;
                p.steps[i].skipped_reason = Some(SkipReason::RunStopped);
                p.dirty_steps.insert(i);
            }
        }
    }
    if lock(&slot.prog).needs_decision {
        // A non-idempotent call was cut off with its outcome unknown: a person must look.
        let _ = sh
            .runs
            .append_audit(audit(
                sh,
                slot,
                AuditKind::NeedsDecision,
                slot.actor.clone(),
            ))
            .await;
    }
    if end.state == RunState::Cancelled {
        let actor = lock(&slot.cancel_actor)
            .clone()
            .unwrap_or(crate::ports::Actor::System);
        let _ = sh
            .runs
            .append_audit(audit(sh, slot, AuditKind::RunCancelled, actor))
            .await;
    }
    flush(sh, slot).await?;
    settle_ledger(sh, slot).await?;
    let (prints, batches) = {
        let p = lock(&slot.prog);
        (p.prints, p.batches.clone())
    };
    let res = durable!(
        sh,
        sh.runs.finish_run(
            &slot.id,
            end.state,
            end.failure.clone(),
            prints,
            batches.clone(),
            sh.now()
        )
    );
    match res {
        Ok(()) => {}
        // Someone else already ended it: the store is right.
        Err(Halt::Dead(StoreError::Conflict)) => {}
        Err(h) => return Err(h),
    }
    lock(&slot.prog).finished = true;
    Ok(Out::Finished)
}

fn audit(sh: &Shared, slot: &RunSlot, kind: AuditKind, actor: crate::ports::Actor) -> AuditEvent {
    let mut e = AuditEvent::new(sh.now(), kind, actor);
    e.flow = Some(slot.flow.clone());
    e.run = Some(slot.id.clone());
    e.revision = Some(slot.def.revision);
    e
}

async fn interrupt(sh: &Arc<Shared>, slot: &Arc<RunSlot>) -> R<()> {
    // The audit row first, then the state: a person looking at an `Interrupted` run finds
    // the reason. The audit is best effort; the state is the safety.
    let _ = sh
        .runs
        .append_audit(audit(
            sh,
            slot,
            AuditKind::NeedsDecision,
            slot.actor.clone(),
        ))
        .await;
    flush(sh, slot).await?;
    durable!(
        sh,
        sh.runs
            .set_run_state(&slot.id, RunState::Interrupted, sh.now())
    )
}

// ---------------------------------------------------------------------------------------
// Steps.

enum Prepared {
    Go(Value),
    Skip,
    Fail(FailureCode),
    /// A `run_batch` has this many rows, more than the room the caps leave: nothing was
    /// mapped.
    Over(usize),
}

fn eval_failure(e: EvalError) -> FailureCode {
    match e {
        EvalError::MissingValue => FailureCode::MissingValue,
        EvalError::TooLarge | EvalError::TooComplex => FailureCode::OutputTooLarge,
        _ => FailureCode::StepFailed,
    }
}

/// The defence in depth behind the validator: the connection, printer and template a step
/// names must be declared in the flow's `requires`, even though the validator already
/// forbids a placeholder there. Nothing from a payload can steer a step to another
/// destination.
fn aliases_declared(def: &FlowDef, kind: ActionKind, params: &Value) -> bool {
    let req = def.requires.as_ref();
    let text = |k: &str| params.get(k).and_then(Value::as_str);
    let in_conns = |a: &str| {
        req.and_then(|r| r.connections.as_ref())
            .is_some_and(|c| c.iter().any(|x| x.alias.as_str() == a))
    };
    let in_printers = |a: &str| {
        req.and_then(|r| r.printers.as_ref())
            .is_some_and(|c| c.iter().any(|x| x.as_str() == a))
    };
    let in_templates = |a: &str| {
        req.and_then(|r| r.templates.as_ref())
            .is_some_and(|c| c.iter().any(|x| x.as_str() == a))
    };
    match kind {
        ActionKind::HttpRequest => text("connection").is_some_and(in_conns),
        ActionKind::Notify => text("connection").is_some_and(|c| c == "local" || in_conns(c)),
        ActionKind::PrintLabel | ActionKind::RunBatch => {
            text("printer").is_some_and(in_printers) && text("template").is_some_and(in_templates)
        }
        _ => true,
    }
}

/// Evaluates `when`, resolves the parameters and applies the deferred mapping of
/// `run_batch`. Pure and synchronous; runs under the progress lock.
fn prepare(p: &mut Progress, slot: &RunSlot, step: &StepDef, room: u32) -> Prepared {
    if let Some(cond) = &step.when {
        match evaluate(cond, &p.cx) {
            Ok(true) => {}
            Ok(false) => return Prepared::Skip,
            Err(e) => return Prepared::Fail(eval_failure(e)),
        }
    }
    let kind = step.action.kind;
    let resolved = match resolve_params(kind, &step.action.params, &p.cx) {
        Ok(r) => r,
        Err(e) => return Prepared::Fail(eval_failure(e)),
    };
    let mut params = resolved.params;
    if !aliases_declared(&slot.def, kind, &params) {
        return Prepared::Fail(FailureCode::StepFailed);
    }
    if let (Some(t), Some(m)) = (&resolved.target, params.as_object_mut()) {
        m.insert("path".to_owned(), Value::String(t.path().to_owned()));
        let q: Map<String, Value> = t
            .query()
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect();
        m.insert("query".to_owned(), Value::Object(q));
    }
    if kind == ActionKind::RunBatch {
        match map_rows(p, &params, room) {
            Ok(rows) => {
                if let Some(m) = params.as_object_mut() {
                    m.remove("mapping");
                    m.insert("rows".to_owned(), Value::Array(rows));
                }
            }
            Err(MapErr::Over(n)) => return Prepared::Over(n),
            Err(MapErr::Fail(code)) => return Prepared::Fail(code),
        }
    }
    Prepared::Go(params)
}

/// Resolves `run_batch.rows` (a path) and `mapping` (per row) into mapped row objects.
/// The number of rows is checked against the room left under the print cap **before** any
/// row is mapped, so a huge array allocates nothing.
fn map_rows(p: &Progress, params: &Value, room: u32) -> Result<Vec<Value>, MapErr> {
    let fail = MapErr::Fail;
    let path = params
        .get("rows")
        .and_then(Value::as_str)
        .and_then(Path::parse)
        .ok_or(fail(FailureCode::StepFailed))?;
    let Some(Value::Array(items)) = p.cx.json(&path) else {
        return Err(fail(FailureCode::MissingValue));
    };
    if items.len() > limits::MAX_PRINT_ROWS {
        return Err(fail(FailureCode::OutputTooLarge));
    }
    // Every row is at least one physical label, so more rows than the room is a cap breach
    // that needs no mapping at all.
    let cap = usize::try_from(room).unwrap_or(usize::MAX);
    if items.len() > cap {
        return Err(MapErr::Over(items.len()));
    }
    let mapping = params.get("mapping").ok_or(fail(FailureCode::StepFailed))?;
    let mut rows = Vec::with_capacity(items.len());
    for (n, item) in items.iter().enumerate() {
        let cx =
            p.cx.with_row(item.clone(), n as u64, limits::MAX_PARAM_STRING_BYTES)
                .map_err(|e| fail(eval_failure(e)))?;
        let row = resolve_mapping_row(mapping, &cx).map_err(|e| fail(eval_failure(e)))?;
        rows.push(Value::Object(row));
    }
    Ok(rows)
}

enum MapErr {
    Over(usize),
    Fail(FailureCode),
}

/// What the attempt loop learned from one attempt.
enum Verdict {
    Success(ActionOutput),
    Failure {
        err: ActionError,
        outcome: AttemptOutcome,
        /// The error happened before any effect (a plan call), so retrying is always safe.
        effect_free: bool,
    },
    Cancelled {
        /// The call was abandoned (or failed in an unknown way) while in flight.
        unknown: bool,
    },
    RunDeadline,
}

fn fail_code(e: &ActionError) -> FailureCode {
    if e.code == ActionErrorCode::Policy && e.message == super::builtin::UNSAFE_DRIVER_MESSAGE {
        FailureCode::UnsafeDriver
    } else if e.code == ActionErrorCode::Policy && e.message == super::builtin::RAW_ELEMENT_MESSAGE
    {
        FailureCode::RawElementRefused
    } else if e.code == ActionErrorCode::Printer
        && e.message == super::builtin::PRINT_DISABLED_MESSAGE
    {
        FailureCode::PrintDisabled
    } else {
        FailureCode::StepFailed
    }
}

/// The error codes that no flag can make retryable.
fn never_retry(c: ActionErrorCode) -> bool {
    matches!(
        c,
        ActionErrorCode::Invalid | ActionErrorCode::Unauthorized | ActionErrorCode::Policy
    )
}

/// Whether the outcome of the call that returned `e` is unknown to the engine. Only a
/// rate limit is a definite "not done"; a timeout, a network or upstream error or an
/// internal one that the executor calls retryable may have had an effect.
fn outcome_unknown(e: &ActionError) -> bool {
    e.code == ActionErrorCode::Timeout
        || (e.retryable && !never_retry(e.code) && e.code != ActionErrorCode::RateLimited)
}

fn push_attempt(p: &mut Progress, i: usize, n: u8, at: crate::ports::Timestamp, waited_ms: u32) {
    let st = &mut p.steps[i];
    st.state = StepState::Running;
    st.attempts.push(AttemptInfo {
        n,
        started_at: at,
        ended_at: None,
        // "Started, outcome unknown" until the answer is recorded: this is the write-ahead
        // marker a crash leaves behind.
        outcome: AttemptOutcome::Interrupted,
        error_code: None,
        waited_before_ms: waited_ms,
    });
    p.dirty_steps.insert(i);
}

fn close_attempt(
    p: &mut Progress,
    i: usize,
    at: crate::ports::Timestamp,
    outcome: AttemptOutcome,
    code: Option<ActionErrorCode>,
) {
    if let Some(a) = p.steps[i].attempts.last_mut() {
        a.ended_at = Some(at);
        a.outcome = outcome;
        a.error_code = code;
    }
    p.dirty_steps.insert(i);
}

/// Ends a step as failed (or, by `on_error`, skipped) and decides whether the run goes on.
fn fail_step(p: &mut Progress, step: &StepDef, i: usize, code: FailureCode) -> StepEnd {
    release_reservation(p, i);
    let on = step.on_error.unwrap_or(OnError::Stop);
    let st = &mut p.steps[i];
    match on {
        OnError::Skip => {
            st.state = StepState::Skipped;
            st.skipped_reason = Some(SkipReason::OnErrorSkip);
        }
        _ => st.state = StepState::Failed,
    }
    p.dirty_steps.insert(i);
    match on {
        OnError::Stop => StepEnd::End(Ending {
            state: RunState::Failed,
            failure: Some(RunFailure::new(Some(step.id.clone()), code)),
        }),
        OnError::Continue | OnError::Skip => {
            p.cursor = i + 1;
            StepEnd::Next
        }
    }
}

/// Records a successful answer: output, variable, prints, batches. Returns the step end.
fn record_success(
    slot: &RunSlot,
    p: &mut Progress,
    step: &StepDef,
    i: usize,
    out: ActionOutput,
    params: &Value,
    now: crate::ports::Timestamp,
) -> StepEnd {
    close_attempt(p, i, now, AttemptOutcome::Succeeded, None);
    if let Some(r) = p.reserved.as_mut() {
        // The executor answered: the labels may well exist, whatever happens to the output.
        r.maybe_effect = true;
    }
    let value = out.value;
    // The kept output is bounded before it is stored or interpolated into later steps.
    if !payload_fits(&value, limits::MAX_CONTEXT_PART_BYTES) {
        return fail_step(p, step, i, FailureCode::OutputTooLarge);
    }
    if step.action.kind == ActionKind::SetVariable {
        let name = params.get("name").and_then(Value::as_str).unwrap_or("");
        let v = value.get("value").cloned().unwrap_or(Value::Null);
        if p.cx.set_var(name, v.clone()).is_err() {
            return fail_step(p, step, i, FailureCode::OutputTooLarge);
        }
        let (stored, changed) = slot.scrub.scrub(&v);
        if changed {
            p.scrubbed.insert(format!("var:{name}"));
        }
        p.vars.insert(name.to_owned(), stored);
    }
    if p.cx
        .set_step_output(step.id.as_str(), value.clone())
        .is_err()
    {
        return fail_step(p, step, i, FailureCode::OutputTooLarge);
    }
    let (stored, changed) = slot.scrub.scrub(&value);
    if changed {
        p.scrubbed.insert(step.id.as_str().to_owned());
    }
    let excerpt = crate::history::output_excerpt(&value);
    p.outputs.insert(step.id.as_str().to_owned(), stored);
    if slot.mode == RunMode::Live {
        if let Some(r) = p.reserved.take()
            && r.step == i
        {
            // The ledger holds the reservation; bring it to what was really submitted.
            let delta = i64::from(out.prints) - i64::from(r.labels);
            if delta != 0 && r.stored {
                p.pending_adj = Some((r.at, delta));
            }
        }
        p.prints = p.prints.saturating_add(out.prints);
        for b in out.batches {
            if p.batches.len() < 100 && !p.batches.iter().any(|x| x.batch == b.batch) {
                p.batches.push(b);
            }
        }
    }
    let st = &mut p.steps[i];
    st.state = StepState::Succeeded;
    st.output_excerpt = Some(excerpt).filter(|e| !e.is_null());
    p.dirty_steps.insert(i);
    p.dirty_ctx = true;
    p.cursor = i + 1;
    StepEnd::Next
}

#[allow(clippy::too_many_lines)]
async fn exec_step(sh: &Arc<Shared>, slot: &Arc<RunSlot>, i: usize) -> R<StepEnd> {
    let step = &slot.def.steps[i];
    let kind = step.action.kind;
    let Some(exec) = sh.actions.get(kind).map(Arc::clone) else {
        let mut p = lock(&slot.prog);
        p.steps[i].state = StepState::Failed;
        p.dirty_steps.insert(i);
        return Ok(StepEnd::End(Ending {
            state: RunState::Failed,
            failure: Some(RunFailure::new(
                Some(step.id.clone()),
                FailureCode::Internal,
            )),
        }));
    };
    let live = slot.mode == RunMode::Live;
    settle_ledger(sh, slot).await?;
    if live && sh.block_for(None, false) == Some(Block::Paused) {
        return hold_run(sh, slot, Hold::Paused, "paused", None).await;
    }
    let defaults = exec.defaults();
    let idempotent = step.idempotent.unwrap_or(defaults.idempotent);
    let plan = RetryPlan::new(step.retry.as_ref(), defaults.max_attempts);
    let timeout = Duration::from_millis(u64::from(
        step.timeout_ms.unwrap_or(defaults.timeout_ms).clamp(
            *limits::TIMEOUT_MS.start() as u32,
            *limits::TIMEOUT_MS.end() as u32,
        ),
    ));

    // An attempt whose answer was never recorded (the previous worker was dropped).
    let unknown = {
        let mut p = lock(&slot.prog);
        let unknown = p.in_flight.take();
        if unknown.is_none()
            && p.steps[i]
                .attempts
                .last()
                .is_some_and(|a| a.ended_at.is_none() && a.outcome == AttemptOutcome::Interrupted)
        {
            // The write-ahead row of an attempt whose executor was never called (the worker
            // was dropped while storing it): not an unknown outcome, so take it back.
            p.steps[i].attempts.pop();
            p.dirty_steps.insert(i);
        }
        unknown
    };
    if unknown.is_some() && !idempotent {
        let mut p = lock(&slot.prog);
        p.steps[i].state = StepState::Interrupted;
        p.dirty_steps.insert(i);
        return Ok(StepEnd::Interrupt);
    }

    let prepared = {
        let mut p = lock(&slot.prog);
        let used = p.prints.saturating_add(p.committed);
        let run_room = slot.print_cap.saturating_sub(used);
        let event_room = slot.event_cap.saturating_sub(used);
        // The step a person confirmed may map what it planned; a dry run only maps
        // (nothing is reserved, no cap applies, the rows are bounded by the format).
        let room = if !live || lock(&slot.confirmed).is_some_and(|(s, _)| s == i) {
            u32::try_from(limits::MAX_PRINT_ROWS).unwrap_or(u32::MAX)
        } else {
            run_room.min(event_room)
        };
        let over = if event_room <= run_room {
            "over_event_ceiling"
        } else {
            "over_run_cap"
        };
        (prepare(&mut p, slot, step, room), over)
    };
    let (prepared, over_detail) = prepared;
    let params = match prepared {
        Prepared::Go(v) => v,
        Prepared::Skip => {
            let mut p = lock(&slot.prog);
            p.steps[i].state = StepState::Skipped;
            p.steps[i].skipped_reason = Some(SkipReason::ConditionFalse);
            p.dirty_steps.insert(i);
            p.cursor = i + 1;
            return Ok(StepEnd::Next);
        }
        Prepared::Fail(code) => {
            let mut p = lock(&slot.prog);
            return Ok(fail_step(&mut p, step, i, code));
        }
        Prepared::Over(rows) => {
            // Every row is at least one label: the confirmation asked for covers the rows.
            let n = u32::try_from(rows).unwrap_or(u32::MAX);
            return hold_run(sh, slot, Hold::Cap, over_detail, Some((i, n))).await;
        }
    };
    if live && let Some(code) = guard_step(sh, slot, i, &params) {
        let mut p = lock(&slot.prog);
        return Ok(fail_step(&mut p, step, i, code));
    }
    let Some(idem) = idem_key(&slot.flow, &slot.root, &step.id) else {
        let mut p = lock(&slot.prog);
        return Ok(fail_step(&mut p, step, i, FailureCode::Internal));
    };
    let batch_key = BatchKey::new(&slot.id, &step.id);
    let mut waited_ms: u32 = 0;
    let mut last_failure = FailureCode::StepFailed;

    loop {
        // `n` numbers the attempt row; `tried` counts the attempts of this decision (a
        // person's retry starts a new budget, bounded by the rows the store keeps).
        let (n, tried, max) = {
            let p = lock(&slot.prog);
            let rows = p.steps[i].attempts.len();
            let base = p
                .attempt_base
                .filter(|(s, _)| *s == i)
                .map_or(0, |(_, b)| b.min(rows));
            let n = p.steps[i].attempts.last().map_or(1, |a| u16::from(a.n) + 1);
            let max = usize::from(plan.max_attempts).min(MAX_ATTEMPT_ROWS.saturating_sub(base));
            (u8::try_from(n).unwrap_or(u8::MAX), rows - base, max)
        };
        if tried >= max {
            let mut p = lock(&slot.prog);
            return Ok(fail_step(&mut p, step, i, last_failure));
        }
        if slot.cancel.token().is_cancelled() {
            return Ok(StepEnd::End(cancelled_ending(slot)));
        }
        let left = remaining(sh, slot);
        if left.is_zero() {
            return Ok(StepEnd::End(timed_out(Some(step.id.clone()))));
        }

        // Before any effect: how many labels, and the cap.
        let mut verdict: Option<Verdict> = None;
        if kind.prints() && live {
            match exec.plan_prints(&params).await {
                Ok(Some(labels)) => match reserve(sh, slot, i, labels).await? {
                    Reserve::Go => {}
                    // Nothing was submitted; the run waits for a person.
                    Reserve::Await => return Ok(StepEnd::Await),
                    Reserve::Defer(d) => return Ok(StepEnd::Defer(d)),
                    Reserve::End(end) => return Ok(StepEnd::End(end)),
                },
                Ok(None) => {
                    // A count that is unknown fails closed: nothing is checked, nothing
                    // is printed.
                    let mut p = lock(&slot.prog);
                    return Ok(fail_step(&mut p, step, i, FailureCode::PrintCountUnknown));
                }
                Err(err) => {
                    verdict = Some(Verdict::Failure {
                        err,
                        outcome: AttemptOutcome::Failed,
                        effect_free: true,
                    });
                }
            }
        }

        let placeholder;
        if verdict.is_none() {
            // Write-ahead: the attempt is in the store before the executor is called.
            {
                let mut p = lock(&slot.prog);
                push_attempt(&mut p, i, n, sh.now(), waited_ms);
            }
            if let Err(h) = flush(sh, slot).await {
                let mut p = lock(&slot.prog);
                p.steps[i].attempts.pop();
                p.dirty_steps.insert(i);
                return Err(h);
            }
            placeholder = true;
            let (asrc, atoken) = CancelSource::new();
            let cx = StepContext::new(
                slot.id.clone(),
                slot.flow.clone(),
                step.id.clone(),
                n,
                idem.clone(),
                batch_key.clone(),
                sh.now().saturating_add(timeout.min(left)),
                atoken,
                Arc::clone(&slot.secrets) as Arc<dyn crate::ports::SecretStore>,
                slot.mode,
            )
            // A step a person confirmed creates a pending batch even in an auto-start flow.
            .with_auto_start(
                slot.auto_start && live && !lock(&slot.confirmed).is_some_and(|(s, _)| s == i),
            );
            let fut = if live {
                exec.execute(&cx, params.clone())
            } else {
                exec.dry_run(&cx, params.clone())
            };
            // From here the outcome is unknown until the answer is recorded below.
            lock(&slot.prog).in_flight = Some(n);
            let end =
                race_attempt(&*sh.clock, fut, timeout, left, &slot.cancel.token(), &asrc).await;
            drop(cx);
            verdict = Some(match end {
                AttemptEnd::Finished(Ok(out)) => Verdict::Success(out),
                AttemptEnd::Finished(Err(err)) => Verdict::Failure {
                    err,
                    outcome: AttemptOutcome::Failed,
                    effect_free: false,
                },
                AttemptEnd::StepTimeout => Verdict::Failure {
                    err: ActionError::transient(ActionErrorCode::Timeout, "the step timed out"),
                    outcome: AttemptOutcome::TimedOut,
                    effect_free: false,
                },
                AttemptEnd::RunDeadline => Verdict::RunDeadline,
                AttemptEnd::Cancelled {
                    late: Some(Ok(out)),
                } => {
                    // It finished inside the grace period: record the real outcome, then
                    // the run ends cancelled.
                    let mut p = lock(&slot.prog);
                    p.in_flight = None;
                    let _ = record_success(slot, &mut p, step, i, out, &params, sh.now());
                    return Ok(StepEnd::End(cancelled_ending_at(slot, i)));
                }
                AttemptEnd::Cancelled { late } => Verdict::Cancelled {
                    unknown: match late {
                        None => true,
                        Some(Err(e)) => outcome_unknown(&e),
                        Some(Ok(_)) => false,
                    },
                },
            });
        } else {
            placeholder = false;
        }

        // Synchronous: record the answer. The guard lives only inside this block, so no
        // lock is held across an `await` (and the future stays `Send`).
        let after = {
            let now = sh.now();
            let verdict = verdict.unwrap_or(Verdict::Cancelled { unknown: false });
            let mut p = lock(&slot.prog);
            p.in_flight = None;
            match verdict {
                Verdict::Success(out) => {
                    After::Flush(record_success(slot, &mut p, step, i, out, &params, now))
                }
                Verdict::Cancelled { unknown } => {
                    if let Some(r) = p.reserved.as_mut() {
                        r.maybe_effect |= unknown;
                    }
                    close_attempt(&mut p, i, now, AttemptOutcome::Cancelled, None);
                    if unknown && !idempotent {
                        p.steps[i].state = StepState::Interrupted;
                        p.needs_decision = true;
                    } else {
                        p.steps[i].state = StepState::Cancelled;
                    }
                    After::Go(StepEnd::End(cancelled_ending_at(slot, i)))
                }
                Verdict::RunDeadline => {
                    if let Some(r) = p.reserved.as_mut() {
                        r.maybe_effect = true;
                    }
                    close_attempt(
                        &mut p,
                        i,
                        now,
                        AttemptOutcome::TimedOut,
                        Some(ActionErrorCode::Timeout),
                    );
                    p.steps[i].state = if idempotent {
                        StepState::Cancelled
                    } else {
                        p.needs_decision = true;
                        StepState::Interrupted
                    };
                    After::Go(StepEnd::End(timed_out(Some(step.id.clone()))))
                }
                Verdict::Failure {
                    err,
                    outcome,
                    effect_free,
                } => {
                    if placeholder {
                        close_attempt(&mut p, i, now, outcome, Some(err.code));
                    } else {
                        // A plan error is an attempt that did nothing; it still counts, so
                        // the loop is bounded.
                        push_attempt(&mut p, i, n, now, waited_ms);
                        close_attempt(&mut p, i, now, outcome, Some(err.code));
                    }
                    last_failure = fail_code(&err);
                    if !effect_free
                        && outcome_unknown(&err)
                        && let Some(r) = p.reserved.as_mut()
                    {
                        r.maybe_effect = true;
                    }
                    // Unknown outcome and not safe to repeat: stop and ask a person,
                    // whatever `on_error` says.
                    if !effect_free && !idempotent && outcome_unknown(&err) {
                        p.steps[i].state = StepState::Interrupted;
                        After::Go(StepEnd::Interrupt)
                    } else {
                        // Here a non-idempotent step can only hold a definite "not done"
                        // answer (a rate limit): every other retryable error was an unknown
                        // outcome and stopped the run above.
                        let may_retry = !never_retry(err.code) && err.retryable;
                        if !may_retry || tried + 1 >= max {
                            After::Go(fail_step(&mut p, step, i, last_failure))
                        } else {
                            let wait = plan.delay(
                                u8::try_from(tried + 1).unwrap_or(u8::MAX),
                                &*sh.rng,
                                err.retry_after,
                            );
                            if wait >= remaining_locked(sh, slot, &p) {
                                // The deadline would pass before the next attempt could start.
                                After::Go(fail_step(&mut p, step, i, last_failure))
                            } else {
                                After::Wait(wait)
                            }
                        }
                    }
                }
            }
        };
        match after {
            After::Go(end) => return Ok(end),
            After::Flush(end) => {
                flush(sh, slot).await?;
                return Ok(end);
            }
            After::Wait(wait) => {
                flush(sh, slot).await?;
                match race_wait(&*sh.clock, wait, remaining(sh, slot), &slot.cancel.token()).await {
                    WaitEnd::Elapsed => {
                        waited_ms = u32::try_from(wait.as_millis()).unwrap_or(u32::MAX);
                    }
                    WaitEnd::Cancelled => return Ok(StepEnd::End(cancelled_ending_at(slot, i))),
                    WaitEnd::RunDeadline => {
                        return Ok(StepEnd::End(timed_out(Some(step.id.clone()))));
                    }
                }
            }
        }
    }
}

/// What to do after an attempt was recorded.
enum After {
    /// Return this step end now (it is flushed by the run's end or the next step).
    Go(StepEnd),
    /// Flush, then return.
    Flush(StepEnd),
    /// Flush, wait, then try again.
    Wait(Duration),
}

fn remaining_locked(sh: &Shared, slot: &RunSlot, p: &Progress) -> Duration {
    p.deadline
        .map_or(slot.run_timeout, |d| d.saturating_sub(sh.clock.monotonic()))
}

fn cancelled_ending_at(slot: &RunSlot, i: usize) -> Ending {
    Ending {
        state: RunState::Cancelled,
        failure: Some(RunFailure::new(
            slot.def.steps.get(i).map(|s| s.id.clone()),
            FailureCode::Cancelled,
        )),
    }
}

/// The step record of a step that was never started.
pub(crate) fn pending_steps(def: &FlowDef) -> Vec<StepInfo> {
    def.steps
        .iter()
        .map(|s| StepInfo::new(s.id.clone(), StepState::Pending))
        .collect()
}

#[allow(dead_code)]
fn _assert_exec_object_safe(_: &dyn ActionExecutor) {}

// ---------------------------------------------------------------------------------------
// Print guards: the bucket, the caps, the ledger, the hold.

/// The ledger window of the daily caps: a sliding 24 hours on the engine's clock.
const DAY: Duration = Duration::from_secs(24 * 3600);

enum Reserve {
    Go,
    Await,
    /// The source bucket is empty for longer than the run has left.
    Defer(Duration),
    End(Ending),
}

/// Parks the run for a person (or for the switch that stops it) and says why. A cap hit
/// (`cap` holds the step and its planned label count) also writes `cap_hit` and
/// quarantines the source connection; the pause and the quarantine write only
/// `run_awaiting_confirmation`. Nothing was submitted. Every audit row is written with
/// retries; a row that cannot be written stops the run for a retry instead of parking it
/// without a record.
async fn hold_run(
    sh: &Arc<Shared>,
    slot: &Arc<RunSlot>,
    hold: Hold,
    detail: &'static str,
    cap: Option<(usize, u32)>,
) -> R<StepEnd> {
    if hold == Hold::Cap && lock(&slot.awaiting).is_none() {
        *lock(&slot.parked_at) = Some(sh.now());
    }
    *lock(&slot.hold) = Some(hold);
    *lock(&slot.awaiting) = cap;
    // A retry after a failed write repeats only the rows that are not written yet.
    let (cap_done, wait_done) = *lock(&slot.logged);
    if cap.is_some() && !cap_done {
        let mut e = audit(sh, slot, AuditKind::CapHit, Actor::System);
        e.detail = Some(detail);
        sh.audit_durable(e).await.map_err(halt)?;
        lock(&slot.logged).0 = true;
    }
    if !wait_done {
        let mut e = audit(sh, slot, AuditKind::RunAwaitingConfirmation, Actor::System);
        e.detail = Some(detail);
        sh.audit_durable(e).await.map_err(halt)?;
        lock(&slot.logged).1 = true;
    }
    if cap.is_some()
        && slot.source_is_connection
        && let Some(src) = &slot.source
    {
        sh.quarantine_now(src, Actor::System, "cap_hit")
            .await
            .map_err(halt)?;
    }
    Ok(StepEnd::Await)
}

/// After a run was parked: if the switch it waits for was reopened in the meantime, move it
/// on at once (the resume found it neither held nor parked).
async fn release_if_resolved(sh: &Arc<Shared>, slot: &Arc<RunSlot>) -> R<()> {
    let hold = *lock(&slot.hold);
    let resolved = {
        let st = lock(&sh.state);
        match hold {
            Some(Hold::Paused) => !st.paused,
            Some(Hold::Quarantined) => {
                !(slot.source_is_connection
                    && slot
                        .source
                        .as_ref()
                        .is_some_and(|s| st.quarantined.contains(s)))
            }
            _ => false,
        }
    };
    if !resolved {
        return Ok(());
    }
    durable!(
        sh,
        sh.runs.set_run_state(&slot.id, RunState::Running, sh.now())
    )?;
    *lock(&slot.hold) = None;
    *lock(&slot.logged) = (false, false);
    let mut st = lock(&sh.state);
    if st.parked.remove(&slot.id) {
        st.queue.push_back(Arc::clone(slot));
    }
    drop(st);
    sh.notify();
    Ok(())
}

/// Before a print step submits anything: the switches, the source bucket, the caps, and
/// then the reservation in the ledger. The order is the one the spec gives: the bucket is in
/// front of the daily caps; the per-event ceiling and the per-run cap look at this run's
/// labels so far (including those of failed steps that may have printed); the two daily caps
/// look at the ledger.
///
/// A person's confirmation covers one step and the count that step planned: for it the
/// bucket, the event ceiling, the run cap and the flow's daily cap are skipped. The pause,
/// the quarantine and the global daily cap are never skipped, and every other step is
/// checked in full. One lock covers the ledger check and the add, so two runs cannot both
/// fit under a cap that only one fits under. A reservation made by an earlier attempt of the
/// same step is reused, never made twice.
#[allow(clippy::too_many_lines)]
async fn reserve(sh: &Arc<Shared>, slot: &Arc<RunSlot>, i: usize, labels: u32) -> R<Reserve> {
    let covered = lock(&slot.confirmed).is_some_and(|(s, n)| s == i && labels <= n);
    let mut bucket_taken = false;
    loop {
        let block = sh.block_for(slot.source.as_deref(), slot.source_is_connection);
        match block {
            Some(Block::Paused) => {
                hold_run(sh, slot, Hold::Paused, "paused", None).await?;
                return Ok(Reserve::Await);
            }
            Some(Block::Quarantined) => {
                hold_run(sh, slot, Hold::Quarantined, "quarantined", None).await?;
                return Ok(Reserve::Await);
            }
            None => {}
        }
        let existing = lock(&slot.prog).reserved.filter(|r| r.step == i);
        if existing.is_some() || covered {
            break;
        }
        let Some(src) = slot.source.as_deref() else {
            break;
        };
        match sh.bucket_take(src, labels) {
            Take::Taken => {
                bucket_taken = true;
                break;
            }
            Take::OverBurst => {
                hold_run(sh, slot, Hold::Cap, "over_bucket_burst", Some((i, labels))).await?;
                return Ok(Reserve::Await);
            }
            Take::Wait(d) => {
                // One empty find per step counts toward quarantine, however often it waits.
                let first = {
                    let mut p = lock(&slot.prog);
                    let first = p.bucket_noted != Some(i);
                    p.bucket_noted = Some(i);
                    first
                };
                if first && sh.note_empty(src) && slot.source_is_connection {
                    sh.quarantine_now(src, Actor::System, "bucket_empty_3x")
                        .await
                        .map_err(halt)?;
                    continue;
                }
                let left = remaining(sh, slot);
                if d >= left {
                    // Longer than the run may take: the event waits `pending`, queued, and
                    // nothing prints ahead of the refill.
                    return Ok(Reserve::Defer(d));
                }
                match race_wait(&*sh.clock, d, left, &slot.cancel.token()).await {
                    WaitEnd::Elapsed => {}
                    WaitEnd::Cancelled => return Ok(Reserve::End(cancelled_ending(slot))),
                    WaitEnd::RunDeadline => return Ok(Reserve::End(timed_out(None))),
                }
            }
        }
    }

    let _guard = sh.caps_lock.lock().await;
    let existing = lock(&slot.prog).reserved.filter(|r| r.step == i);
    if existing.is_none() {
        let used = {
            let p = lock(&slot.prog);
            p.prints.saturating_add(p.committed)
        };
        let total = used.saturating_add(labels);
        let now = sh.ledger_now();
        // No upper bound: rows written "in the future" by a clock that stepped back count.
        let window = LedgerWindow {
            since: now.saturating_sub(DAY),
            until: Timestamp::from_millis(i64::MAX),
        };
        let flow_sum = durable!(sh, sh.runs.ledger_sum(Some(&slot.flow), window))?;
        let all_sum = durable!(sh, sh.runs.ledger_sum(None, window))?;
        let add = u64::from(labels);
        let breach = if !covered && total > slot.event_cap {
            Some("over_event_ceiling")
        } else if !covered && total > slot.print_cap {
            Some("over_run_cap")
        } else if !covered && flow_sum.saturating_add(add) > u64::from(slot.flow_day_cap) {
            Some("over_flow_day_cap")
        } else if all_sum.saturating_add(add) > u64::from(sh.cfg.max_labels_per_day_global) {
            Some("over_day_cap")
        } else {
            None
        };
        if let Some(why) = breach {
            if bucket_taken && let Some(src) = slot.source.as_deref() {
                sh.bucket_refund(src, labels);
            }
            drop(_guard);
            hold_run(sh, slot, Hold::Cap, why, Some((i, labels))).await?;
            return Ok(Reserve::Await);
        }
    }
    let r = {
        let mut p = lock(&slot.prog);
        match p.reserved.filter(|r| r.step == i) {
            Some(r) => r,
            None => {
                let r = Reservation {
                    step: i,
                    labels,
                    at: sh.ledger_now(),
                    stored: false,
                    maybe_effect: false,
                };
                p.reserved = Some(r);
                r
            }
        }
    };
    if !r.stored {
        durable!(
            sh,
            sh.runs.ledger_add(&slot.flow, r.at, i64::from(r.labels))
        )?;
        if let Some(x) = lock(&slot.prog).reserved.as_mut() {
            x.stored = true;
        }
    }
    Ok(Reserve::Go)
}

/// Takes back the reservation of a step that ended without any chance of a label.
fn release_reservation(p: &mut Progress, i: usize) {
    if let Some(r) = p.reserved.take()
        && r.step == i
        && r.stored
    {
        if r.maybe_effect {
            // The labels may exist: they count against this run's cap and ceiling too.
            p.committed = p.committed.saturating_add(r.labels);
            p.dirty_ctx = true;
        } else {
            p.pending_adj = Some((r.at, -i64::from(r.labels)));
        }
    }
}

/// Writes a decided ledger adjustment. The mark is cleared only after the write, so a
/// dropped future repeats it (at worst the ledger over-counts, never under-counts).
async fn settle_ledger(sh: &Arc<Shared>, slot: &Arc<RunSlot>) -> R<()> {
    let adj = lock(&slot.prog).pending_adj;
    if let Some((at, delta)) = adj {
        durable!(sh, sh.runs.ledger_add(&slot.flow, at, delta))?;
        lock(&slot.prog).pending_adj = None;
    }
    Ok(())
}

/// The run-time re-check of what leaves the machine and what prints: every payload or
/// response field a request would carry must still be exportable to its destination, and
/// a print template must hold no raw printer-command element. Without a host the engine
/// cannot ask, so it refuses a step that sends anything but literals.
fn guard_step(sh: &Shared, slot: &RunSlot, i: usize, params: &Value) -> Option<FailureCode> {
    let mine = slot.egress.iter().filter(|e| e.step == i);
    match sh.host.as_deref() {
        None => {
            if mine.count() > 0 {
                return Some(FailureCode::FieldNotExportable);
            }
        }
        Some(host) => {
            if mine
                .into_iter()
                .any(|e| !crate::host::egress_allowed(e, host))
            {
                return Some(FailureCode::FieldNotExportable);
            }
            let kind = slot.def.steps[i].action.kind;
            if kind.prints()
                && params
                    .get("template")
                    .and_then(Value::as_str)
                    .is_some_and(|t| host.template_has_raw_element(t))
            {
                return Some(FailureCode::RawElementRefused);
            }
        }
    }
    None
}
