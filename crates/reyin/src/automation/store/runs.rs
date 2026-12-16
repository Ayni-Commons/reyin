//! [`SqliteRunStore`]: the flow engine's `RunStore` over `automation.db`
//! (`flow_runs`, `flow_steps`, `flow_run_context`, `flow_applied_versions`, `print_ledger` and
//! the flow audit rows).
//!
//! * `begin_run_claiming` is one immediate transaction: the dedupe claim (a column pair of the
//!   run row), the applied version, the run and its resume context (the payload copy HK-I10
//!   asks for). All of it or none, also on a crash, a dropped caller or an error half way. It
//!   does not touch the delivery row: that moves from `pending` to `handed_off` (body cleared)
//!   when the host calls `mark_handed_off` after every matching flow has claimed, so a flow
//!   that answered `Busy`, or a crash between two claims, still finds the body to re-feed.
//! * The claim outlives the run: `finish_run` never touches it, and `prune` clears a claim
//!   only when its run is finished, then lets the run go only when nothing names it (a
//!   foreign key refuses the delete as a second line). An unfinished run keeps its claim and
//!   its applied version whatever the cut-off says.
//! * The context holds what the engine hands over and is deleted in the transaction that ends
//!   the run; the write-ahead log is truncated afterwards. Errors and `Debug` output carry no
//!   stored value.
//!
//! Calls run synchronously at the first poll of the returned future, as the in-memory store
//! does, so a future dropped before it is polled has done nothing.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use reyin_flow::limits;
use reyin_flow::ports::payload_fits;
use reyin_flow::{
    ActionErrorCode, Actor, AttemptInfo, AttemptOutcome, AuditEvent, AuditFilter, AuditKind,
    BatchRef, BatchState, BoxFuture, ClaimOutcome, EventVersion, FailureCode, FlowId, Label,
    LedgerWindow, NewRun, PruneCutoffs, PruneReport, RunContext, RunFailure, RunFilter, RunId,
    RunInfo, RunMode, RunState, RunStore, SkipReason, StepId, StepInfo, StepState,
    StoreError as FlowErr, Timestamp,
};
use rusqlite::{OptionalExtension, params};
use serde_json::{Value, json};

use super::{AutomationDb, StoreError, Tx};

/// The most rows `flow_runs` holds; a new run beyond it is refused with `Full` until
/// `prune` makes room.
pub const MAX_RUN_ROWS: u64 = 100_000;
/// The most rows `print_ledger` holds.
pub const MAX_LEDGER_ROWS: u64 = 100_000;
/// The largest ledger delta accepted, so a sum cannot overflow.
const MAX_LEDGER_DELTA: i64 = 1_000_000;

impl From<StoreError> for FlowErr {
    fn from(e: StoreError) -> Self {
        match e {
            StoreError::Full => FlowErr::Full,
            StoreError::Invalid(what) => FlowErr::Invalid { what },
            StoreError::Sqlite("constraint") | StoreError::NotInProgress => FlowErr::Conflict,
            StoreError::Sqlite("corrupt")
            | StoreError::ForeignFile
            | StoreError::SchemaMismatch
            | StoreError::AuditChainBroken(_) => FlowErr::Corrupt,
            _ => FlowErr::Unavailable,
        }
    }
}

/// The error of this module's internals: it lets `?` take a SQLite error, a facade error and
/// a flow store error alike (the orphan rule forbids a direct conversion).
#[derive(Debug)]
pub(super) struct Fe(pub(super) FlowErr);

impl From<FlowErr> for Fe {
    fn from(e: FlowErr) -> Self {
        Fe(e)
    }
}

impl From<StoreError> for Fe {
    fn from(e: StoreError) -> Self {
        Fe(e.into())
    }
}

impl From<rusqlite::Error> for Fe {
    fn from(e: rusqlite::Error) -> Self {
        Fe(StoreError::from(e).into())
    }
}

impl From<Fe> for FlowErr {
    fn from(e: Fe) -> Self {
        e.0
    }
}

pub(super) type R<T> = Result<T, Fe>;

const TERMINAL: &str = "('succeeded', 'failed', 'cancelled', 'timed_out')";

// ---- text forms of the enums: a value outside them is refused, never guessed ----

pub(super) fn actor_cols(a: &Actor) -> R<(&'static str, Option<String>)> {
    Ok(match a {
        Actor::System => ("system", None),
        Actor::Local { label } => ("local", Some(label.as_str().to_owned())),
        Actor::Api { token_name } => ("api", Some(token_name.as_str().to_owned())),
        _ => return Err(FlowErr::Invalid { what: "actor" }.into()),
    })
}

pub(super) fn actor_of(kind: &str, label: Option<&str>) -> R<Actor> {
    let l = || label.and_then(Label::parse).ok_or(FlowErr::Corrupt);
    Ok(match kind {
        "system" => Actor::System,
        "local" => Actor::Local { label: l()? },
        "api" => Actor::Api { token_name: l()? },
        _ => return Err(FlowErr::Corrupt.into()),
    })
}

macro_rules! text_enum {
    ($to:ident, $of:ident, $t:ty, { $($v:path => $s:literal),+ $(,)? }) => {
        fn $to(v: $t) -> R<&'static str> {
            Ok(match v { $($v => $s,)+ _ => return Err(FlowErr::Invalid { what: "state" }.into()) })
        }
        fn $of(s: &str) -> R<$t> {
            Ok(match s { $($s => $v,)+ _ => return Err(FlowErr::Corrupt.into()) })
        }
    };
}

text_enum!(run_state_text, run_state_of, RunState, {
    RunState::Queued => "queued",
    RunState::Running => "running",
    RunState::AwaitingConfirmation => "awaiting_confirmation",
    RunState::Succeeded => "succeeded",
    RunState::Failed => "failed",
    RunState::Cancelled => "cancelled",
    RunState::TimedOut => "timed_out",
    RunState::Interrupted => "interrupted",
});
text_enum!(step_state_text, step_state_of, StepState, {
    StepState::Pending => "pending",
    StepState::Running => "running",
    StepState::Succeeded => "succeeded",
    StepState::Failed => "failed",
    StepState::Skipped => "skipped",
    StepState::Cancelled => "cancelled",
    StepState::Interrupted => "interrupted",
});
text_enum!(skip_text, skip_of, SkipReason, {
    SkipReason::ConditionFalse => "condition_false",
    SkipReason::OnErrorSkip => "on_error_skip",
    SkipReason::RunStopped => "run_stopped",
});
text_enum!(outcome_text, outcome_of, AttemptOutcome, {
    AttemptOutcome::Succeeded => "succeeded",
    AttemptOutcome::Failed => "failed",
    AttemptOutcome::TimedOut => "timed_out",
    AttemptOutcome::Cancelled => "cancelled",
    AttemptOutcome::Interrupted => "interrupted",
});
text_enum!(code_text, code_of, ActionErrorCode, {
    ActionErrorCode::Invalid => "invalid",
    ActionErrorCode::Unauthorized => "unauthorized",
    ActionErrorCode::NotFound => "not_found",
    ActionErrorCode::RateLimited => "rate_limited",
    ActionErrorCode::Upstream => "upstream",
    ActionErrorCode::Network => "network",
    ActionErrorCode::Policy => "policy",
    ActionErrorCode::Printer => "printer",
    ActionErrorCode::Timeout => "timeout",
    ActionErrorCode::Internal => "internal",
});
text_enum!(failure_text, failure_of, FailureCode, {
    FailureCode::StepFailed => "step_failed",
    FailureCode::Timeout => "timeout",
    FailureCode::UnsafeDriver => "unsafe_driver",
    FailureCode::OutputTooLarge => "output_too_large",
    FailureCode::MissingValue => "missing_value",
    FailureCode::Cancelled => "cancelled",
    FailureCode::Internal => "internal",
    FailureCode::RawElementRefused => "raw_element_refused",
    FailureCode::PrintCountUnknown => "print_count_unknown",
    FailureCode::FieldNotExportable => "field_not_exportable",
    FailureCode::DecisionExpired => "decision_expired",
    FailureCode::PrintDisabled => "print_disabled",
});
text_enum!(batch_text, batch_of, BatchState, {
    BatchState::Pending => "pending",
    BatchState::Running => "running",
    BatchState::Completed => "completed",
    BatchState::CompletedWithFailures => "completed_with_failures",
    BatchState::Failed => "failed",
    BatchState::Canceled => "canceled",
});
text_enum!(audit_text, audit_of, AuditKind, {
    AuditKind::FlowPut => "flow_put",
    AuditKind::FlowEnabled => "flow_enabled",
    AuditKind::FlowDisabled => "flow_disabled",
    AuditKind::FlowDeleted => "flow_deleted",
    AuditKind::RunCreated => "run_created",
    AuditKind::RunConfirmed => "run_confirmed",
    AuditKind::RunCancelled => "run_cancelled",
    AuditKind::NeedsDecision => "needs_decision",
    AuditKind::CapHit => "cap_hit",
    AuditKind::RunAwaitingConfirmation => "run_awaiting_confirmation",
    AuditKind::EnginePaused => "engine_paused",
    AuditKind::EngineResumed => "engine_resumed",
    AuditKind::ConnectionQuarantined => "connection_quarantined",
    AuditKind::ConnectionReleased => "connection_released",
    AuditKind::HistoryPurged => "history_purged",
    AuditKind::RunRecovered => "run_recovered",
    AuditKind::DecisionExpired => "decision_expired",
    AuditKind::DecisionRecorded => "decision_recorded",
    AuditKind::LocalNotice => "local_notice",
});

fn mode_text(m: RunMode) -> R<&'static str> {
    match m {
        RunMode::Live => Ok("live"),
        RunMode::Dry => Ok("dry"),
        _ => Err(FlowErr::Invalid { what: "mode" }.into()),
    }
}

fn mode_of(s: &str) -> R<RunMode> {
    match s {
        "live" => Ok(RunMode::Live),
        "dry" => Ok(RunMode::Dry),
        _ => Err(FlowErr::Corrupt.into()),
    }
}

fn json_of(s: &str) -> R<Value> {
    serde_json::from_str(s).map_err(|_| FlowErr::Corrupt.into())
}

fn json_text(v: &Value) -> R<String> {
    serde_json::to_string(v).map_err(|_| FlowErr::Invalid { what: "value" }.into())
}

fn blob32(v: Vec<u8>) -> R<[u8; 32]> {
    v.try_into().map_err(|_| FlowErr::Corrupt.into())
}

fn is_key(s: &str) -> bool {
    !s.is_empty() && s.len() <= limits::MAX_EVENT_KEY_BYTES && !s.chars().any(char::is_control)
}

/// A fixed code of an audit row: `[a-z0-9_.-]`, 1 to 64.
fn is_code(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
        })
}

/// Gives a stored detail code the `'static` lifetime the audit type wants. The codes come
/// from the engine's fixed list, so the table is tiny; it is capped so a damaged file cannot
/// grow it.
fn intern(s: &str) -> &'static str {
    static TABLE: Mutex<Option<HashMap<String, &'static str>>> = Mutex::new(None);
    let mut g = TABLE.lock().unwrap_or_else(PoisonError::into_inner);
    let map = g.get_or_insert_with(HashMap::new);
    if let Some(v) = map.get(s) {
        return v;
    }
    if map.len() >= 256 {
        return "other";
    }
    let leaked: &'static str = Box::leak(s.to_owned().into_boxed_str());
    map.insert(s.to_owned(), leaked);
    leaked
}

fn count(tx: &Tx<'_>, sql: &str) -> R<u64> {
    let n: i64 = tx.sqlite().query_row(sql, [], |r| r.get(0))?;
    Ok(u64::try_from(n).unwrap_or(0))
}

fn attempts_json(a: &[AttemptInfo]) -> R<String> {
    let rows: R<Vec<Value>> = a
        .iter()
        .map(|x| {
            Ok(json!([
                x.n,
                x.started_at.as_millis(),
                x.ended_at.map(Timestamp::as_millis),
                outcome_text(x.outcome)?,
                x.error_code.map(code_text).transpose()?,
                x.waited_before_ms,
            ]))
        })
        .collect();
    json_text(&Value::Array(rows?))
}

fn attempts_of(s: &str) -> R<Vec<AttemptInfo>> {
    let bad = || FlowErr::Corrupt;
    let v = json_of(s)?;
    let mut out = Vec::new();
    for a in v.as_array().ok_or_else(bad)? {
        let a = a.as_array().filter(|a| a.len() == 6).ok_or_else(bad)?;
        out.push(AttemptInfo::new(
            u8::try_from(a[0].as_u64().ok_or_else(bad)?).map_err(|_| bad())?,
            Timestamp::from_millis(a[1].as_i64().ok_or_else(bad)?),
            match &a[2] {
                Value::Null => None,
                v => Some(Timestamp::from_millis(v.as_i64().ok_or_else(bad)?)),
            },
            outcome_of(a[3].as_str().ok_or_else(bad)?)?,
            match &a[4] {
                Value::Null => None,
                v => Some(code_of(v.as_str().ok_or_else(bad)?)?),
            },
            u32::try_from(a[5].as_u64().ok_or_else(bad)?).map_err(|_| bad())?,
        ));
    }
    Ok(out)
}

fn batches_json(b: &[BatchRef]) -> R<String> {
    let rows: R<Vec<Value>> = b
        .iter()
        .map(|x| Ok(json!([x.batch, x.final_state.map(batch_text).transpose()?])))
        .collect();
    json_text(&Value::Array(rows?))
}

fn batches_of(s: &str) -> R<Vec<BatchRef>> {
    let bad = || FlowErr::Corrupt;
    let v = json_of(s)?;
    let mut out = Vec::new();
    for b in v.as_array().ok_or_else(bad)? {
        let b = b.as_array().filter(|b| b.len() == 2).ok_or_else(bad)?;
        let mut r = BatchRef::new(b[0].as_str().ok_or_else(bad)?);
        r.final_state = match &b[1] {
            Value::Null => None,
            v => Some(batch_of(v.as_str().ok_or_else(bad)?)?),
        };
        out.push(r);
    }
    Ok(out)
}

const RUN_COLUMNS: &str = "run_id, flow_id, revision, definition_hash, mode, state, state_at, \
    created_at, started_at, ended_at, failure_step, failure_code, prints, payload_digest, \
    payload_excerpt, actor_kind, actor_label, batches";

fn read_run(tx: &Tx<'_>, r: &rusqlite::Row<'_>) -> R<RunInfo> {
    let bad = || FlowErr::Corrupt;
    let id = RunId::parse(&r.get::<_, String>(0)?).ok_or_else(bad)?;
    let flow = FlowId::parse(&r.get::<_, String>(1)?).ok_or_else(bad)?;
    let actor = actor_of(
        &r.get::<_, String>(15)?,
        r.get::<_, Option<String>>(16)?.as_deref(),
    )?;
    let mut nr = NewRun::new(
        id.clone(),
        flow,
        u32::try_from(r.get::<_, i64>(2)?).map_err(|_| bad())?,
        mode_of(&r.get::<_, String>(4)?)?,
        actor,
        Timestamp::from_millis(r.get(7)?),
    );
    nr.definition_hash = blob32(r.get(3)?)?;
    nr.payload_digest = blob32(r.get(13)?)?;
    nr.payload_excerpt = json_of(&r.get::<_, String>(14)?)?;
    let mut info = RunInfo::queued(nr);
    info.state = run_state_of(&r.get::<_, String>(5)?)?;
    info.state_at = Timestamp::from_millis(r.get(6)?);
    info.started_at = r.get::<_, Option<i64>>(8)?.map(Timestamp::from_millis);
    info.ended_at = r.get::<_, Option<i64>>(9)?.map(Timestamp::from_millis);
    info.failure = match r.get::<_, Option<String>>(11)? {
        None => None,
        Some(code) => Some(RunFailure::new(
            r.get::<_, Option<String>>(10)?
                .map(|s| StepId::parse(&s).ok_or_else(bad))
                .transpose()?,
            failure_of(&code)?,
        )),
    };
    info.prints = u32::try_from(r.get::<_, i64>(12)?).map_err(|_| bad())?;
    info.batches = batches_of(&r.get::<_, String>(17)?)?;
    let mut stmt = tx.sqlite().prepare(
        "SELECT step_id, state, attempts, output_excerpt, skipped_reason, items \
         FROM flow_steps WHERE run_id = ?1 ORDER BY position",
    )?;
    let mut rows = stmt.query(params![id.as_str()])?;
    while let Some(s) = rows.next()? {
        let mut step = StepInfo::new(
            StepId::parse(&s.get::<_, String>(0)?).ok_or_else(bad)?,
            step_state_of(&s.get::<_, String>(1)?)?,
        );
        step.attempts = attempts_of(&s.get::<_, String>(2)?)?;
        step.output_excerpt = s
            .get::<_, Option<String>>(3)?
            .map(|t| json_of(&t))
            .transpose()?;
        step.skipped_reason = s
            .get::<_, Option<String>>(4)?
            .map(|t| skip_of(&t))
            .transpose()?;
        step.items = s
            .get::<_, Option<i64>>(5)?
            .map(|n| u16::try_from(n).map_err(|_| bad()))
            .transpose()?;
        info.steps.push(step);
    }
    Ok(info)
}

fn load_run(tx: &Tx<'_>, id: &RunId) -> R<Option<RunInfo>> {
    let mut stmt = tx.sqlite().prepare(&format!(
        "SELECT {RUN_COLUMNS} FROM flow_runs WHERE run_id = ?1"
    ))?;
    let mut rows = stmt.query(params![id.as_str()])?;
    match rows.next()? {
        Some(r) => Ok(Some(read_run(tx, r)?)),
        None => Ok(None),
    }
}

fn state_of_run(tx: &Tx<'_>, id: &RunId) -> R<RunState> {
    let s: Option<String> = tx
        .sqlite()
        .query_row(
            "SELECT state FROM flow_runs WHERE run_id = ?1",
            params![id.as_str()],
            |r| r.get(0),
        )
        .optional()?;
    run_state_of(&s.ok_or(FlowErr::NotFound)?)
}

/// The three stored texts of a context, after the size checks of the trait.
fn context_texts(ctx: &RunContext) -> R<(String, String, String)> {
    let ok = payload_fits(&ctx.payload, limits::MAX_CONTEXT_PAYLOAD_BYTES)
        && payload_fits(&ctx.vars, limits::MAX_CONTEXT_PART_BYTES)
        && payload_fits(&ctx.outputs, 16 * limits::MAX_CONTEXT_PART_BYTES);
    if !ok {
        return Err(FlowErr::Invalid {
            what: "run context",
        }
        .into());
    }
    Ok((
        json_text(&ctx.payload)?,
        json_text(&ctx.vars)?,
        json_text(&ctx.outputs)?,
    ))
}

fn limit_of(n: usize) -> i64 {
    let n = if n == 0 {
        limits::MAX_LIST_ROWS
    } else {
        n.min(limits::MAX_LIST_ROWS)
    };
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// The run store over `automation.db`.
pub struct SqliteRunStore {
    db: Arc<AutomationDb>,
}

impl fmt::Debug for SqliteRunStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SqliteRunStore")
    }
}

impl SqliteRunStore {
    /// A store over `db`. Several stores may share one `db`.
    #[must_use]
    pub fn new(db: Arc<AutomationDb>) -> Self {
        Self { db }
    }

    fn tx<T>(&self, f: impl FnOnce(&Tx<'_>) -> R<T>) -> Result<T, FlowErr> {
        self.db.transaction_as::<T, Fe>(f).map_err(|e| e.0)
    }

    fn rd<T>(&self, f: impl FnOnce(&Tx<'_>) -> R<T>) -> Result<T, FlowErr> {
        self.db.read_as::<T, Fe>(f).map_err(|e| e.0)
    }

    /// Truncates the log after buyer data was removed; a failure keeps the due mark for the
    /// next call and never changes the committed result.
    fn scrub_after(&self, removed: bool) {
        if removed {
            self.db.scrub_due();
        }
        let _ = self.db.scrub();
    }

    fn claim(
        &self,
        flow: &FlowId,
        dedupe: Option<&str>,
        business: Option<&str>,
        version: Option<EventVersion>,
        new_run: &NewRun,
    ) -> Result<ClaimOutcome, FlowErr> {
        if *flow != new_run.flow {
            return Err(FlowErr::Invalid { what: "flow" });
        }
        if !(dedupe.is_none_or(is_key) && business.is_none_or(is_key)) {
            return Err(FlowErr::Invalid { what: "key" });
        }
        if version.is_some() && business.is_none() {
            return Err(FlowErr::Invalid {
                what: "version without business key",
            });
        }
        if !payload_fits(&new_run.payload_excerpt, limits::MAX_EXCERPT_BYTES) {
            return Err(FlowErr::Invalid {
                what: "payload excerpt",
            });
        }
        let (kind, label) = actor_cols(&new_run.actor)?;
        let mode = mode_text(new_run.mode)?;
        let excerpt = json_text(&new_run.payload_excerpt)?;
        let context = new_run.context.as_ref().map(context_texts).transpose()?;
        let ver = version.map(|v| v.0.to_be_bytes().to_vec());
        let at = new_run.created_at.as_millis();
        let out = self.tx(|tx| {
            let t = tx.sqlite();
            let exists: bool = t.query_row(
                "SELECT EXISTS (SELECT 1 FROM flow_runs WHERE run_id = ?1)",
                params![new_run.id.as_str()],
                |r| r.get(0),
            )?;
            if exists {
                return Err(FlowErr::Conflict.into());
            }
            if count(tx, "SELECT count(*) FROM flow_runs")? >= MAX_RUN_ROWS {
                return Err(FlowErr::Full.into());
            }
            if let Some(k) = dedupe {
                let held: Option<String> = t
                    .query_row(
                        "SELECT run_id FROM flow_runs WHERE flow_id = ?1 AND dedupe_key = ?2",
                        params![flow.as_str(), k],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(h) = held {
                    let id = RunId::parse(&h).ok_or(FlowErr::Corrupt)?;
                    return Ok(ClaimOutcome::Existing(id));
                }
            }
            if let Some(b) = business {
                let applied: Option<Option<Vec<u8>>> = t
                    .query_row(
                        "SELECT version FROM flow_applied_versions \
                         WHERE flow_id = ?1 AND business_key = ?2",
                        params![flow.as_str(), b],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(stored) = applied {
                    let stored = stored
                        .map(|v| <[u8; 8]>::try_from(v).map_err(|_| FlowErr::Corrupt))
                        .transpose()?
                        .map(u64::from_be_bytes);
                    match (version, stored) {
                        (Some(v), Some(s)) if v.0 > s => {}
                        _ => return Ok(ClaimOutcome::Stale),
                    }
                }
            }
            t.execute(
                "INSERT INTO flow_runs (run_id, flow_id, revision, definition_hash, mode, state, \
                 state_at, created_at, payload_digest, payload_excerpt, actor_kind, actor_label, \
                 dedupe_key, claimed_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, 'queued', ?6, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    new_run.id.as_str(),
                    flow.as_str(),
                    new_run.revision,
                    &new_run.definition_hash[..],
                    mode,
                    at,
                    &new_run.payload_digest[..],
                    excerpt,
                    kind,
                    label,
                    dedupe,
                    dedupe.map(|_| at),
                ],
            )?;
            if let Some(b) = business {
                t.execute(
                    "INSERT OR REPLACE INTO flow_applied_versions \
                     (flow_id, business_key, version, run_id, applied_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![flow.as_str(), b, ver, new_run.id.as_str(), at],
                )?;
            }
            if let Some((p, v, o)) = &context {
                // The resume context is part of the claim (HK-I10): the delivery's body can
                // go as soon as the hand-off completes, and a restart can still resume this
                // run. The delivery row itself is not touched here; the host moves it on
                // after every matching flow has claimed.
                t.execute(
                    "INSERT INTO flow_run_context (run_id, payload, vars_json, outputs_json) \
                     VALUES (?1, ?2, ?3, ?4)",
                    params![new_run.id.as_str(), p, v, o],
                )?;
            }
            Ok(ClaimOutcome::Created(new_run.id.clone()))
        })?;
        Ok(out)
    }
}

impl RunStore for SqliteRunStore {
    fn begin_run_claiming<'a>(
        &'a self,
        flow_id: &'a FlowId,
        dedupe_key: Option<&'a str>,
        business_key: Option<&'a str>,
        version: Option<EventVersion>,
        new_run: NewRun,
    ) -> BoxFuture<'a, Result<ClaimOutcome, FlowErr>> {
        Box::pin(async move { self.claim(flow_id, dedupe_key, business_key, version, &new_run) })
    }

    fn set_run_state<'a>(
        &'a self,
        run: &'a RunId,
        state: RunState,
        at: Timestamp,
    ) -> BoxFuture<'a, Result<(), FlowErr>> {
        Box::pin(async move {
            if state.is_terminal() {
                return Err(FlowErr::Invalid { what: "state" });
            }
            let text = run_state_text(state)?;
            self.tx(|tx| {
                if state_of_run(tx, run)?.is_terminal() {
                    return Err(FlowErr::Conflict.into());
                }
                tx.sqlite().execute(
                    "UPDATE flow_runs SET state = ?2, state_at = ?3, \
                     started_at = CASE WHEN ?2 = 'running' AND started_at IS NULL \
                                       THEN ?3 ELSE started_at END WHERE run_id = ?1",
                    params![run.as_str(), text, at.as_millis()],
                )?;
                Ok(())
            })
        })
    }

    fn update_step<'a>(
        &'a self,
        run: &'a RunId,
        step: StepInfo,
    ) -> BoxFuture<'a, Result<(), FlowErr>> {
        Box::pin(async move {
            let ok = step.attempts.len() <= 5
                && step
                    .output_excerpt
                    .as_ref()
                    .is_none_or(|v| payload_fits(v, limits::MAX_EXCERPT_BYTES));
            if !ok {
                return Err(FlowErr::Invalid { what: "step" });
            }
            let state = step_state_text(step.state)?;
            let attempts = attempts_json(&step.attempts)?;
            let excerpt = step.output_excerpt.as_ref().map(json_text).transpose()?;
            let skipped = step.skipped_reason.map(skip_text).transpose()?;
            self.tx(|tx| {
                let t = tx.sqlite();
                if state_of_run(tx, run)?.is_terminal() {
                    return Err(FlowErr::Conflict.into());
                }
                let known: bool = t.query_row(
                    "SELECT EXISTS (SELECT 1 FROM flow_steps WHERE run_id = ?1 AND step_id = ?2)",
                    params![run.as_str(), step.id.as_str()],
                    |r| r.get(0),
                )?;
                if known {
                    t.execute(
                        "UPDATE flow_steps SET state = ?3, attempts = ?4, output_excerpt = ?5, \
                         skipped_reason = ?6, items = ?7 WHERE run_id = ?1 AND step_id = ?2",
                        params![
                            run.as_str(),
                            step.id.as_str(),
                            state,
                            attempts,
                            excerpt,
                            skipped,
                            step.items
                        ],
                    )?;
                } else {
                    let n: i64 = t.query_row(
                        "SELECT count(*) FROM flow_steps WHERE run_id = ?1",
                        params![run.as_str()],
                        |r| r.get(0),
                    )?;
                    if usize::try_from(n).unwrap_or(usize::MAX) >= *limits::STEPS.end() {
                        return Err(FlowErr::Invalid { what: "step" }.into());
                    }
                    t.execute(
                        "INSERT INTO flow_steps (run_id, position, step_id, state, attempts, \
                         output_excerpt, skipped_reason, items) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                        params![
                            run.as_str(),
                            n,
                            step.id.as_str(),
                            state,
                            attempts,
                            excerpt,
                            skipped,
                            step.items
                        ],
                    )?;
                }
                Ok(())
            })
        })
    }

    fn finish_run<'a>(
        &'a self,
        run: &'a RunId,
        state: RunState,
        failure: Option<RunFailure>,
        prints: u32,
        batches: Vec<BatchRef>,
        at: Timestamp,
    ) -> BoxFuture<'a, Result<(), FlowErr>> {
        Box::pin(async move {
            if !state.is_terminal() || batches.len() > 100 {
                return Err(FlowErr::Invalid { what: "state" });
            }
            let text = run_state_text(state)?;
            let (fstep, fcode) = match &failure {
                Some(f) => (
                    f.step.as_ref().map(|s| s.as_str().to_owned()),
                    Some(failure_text(f.code)?),
                ),
                None => (None, None),
            };
            let batches = batches_json(&batches)?;
            self.tx(|tx| {
                if state_of_run(tx, run)?.is_terminal() {
                    return Err(FlowErr::Conflict.into());
                }
                // The state and the deletion of the context are one commit; the claim and
                // the applied version are not touched.
                tx.sqlite().execute(
                    "UPDATE flow_runs SET state = ?2, state_at = ?3, ended_at = ?3, \
                     failure_step = ?4, failure_code = ?5, prints = ?6, batches = ?7 \
                     WHERE run_id = ?1",
                    params![
                        run.as_str(),
                        text,
                        at.as_millis(),
                        fstep,
                        fcode,
                        prints,
                        batches
                    ],
                )?;
                tx.sqlite().execute(
                    "DELETE FROM flow_run_context WHERE run_id = ?1",
                    params![run.as_str()],
                )?;
                Ok(())
            })?;
            self.scrub_after(true);
            Ok(())
        })
    }

    fn get_run<'a>(&'a self, run: &'a RunId) -> BoxFuture<'a, Result<Option<RunInfo>, FlowErr>> {
        Box::pin(async move { self.rd(|tx| load_run(tx, run)) })
    }

    fn list_runs<'a>(
        &'a self,
        filter: &'a RunFilter,
    ) -> BoxFuture<'a, Result<Vec<RunInfo>, FlowErr>> {
        Box::pin(async move {
            let state = filter.state.map(run_state_text).transpose()?;
            self.rd(|tx| {
                let mut stmt = tx.sqlite().prepare(&format!(
                    "SELECT {RUN_COLUMNS} FROM flow_runs \
                     WHERE (?1 IS NULL OR flow_id = ?1) AND (?2 IS NULL OR state = ?2) \
                     ORDER BY created_at DESC, run_id DESC LIMIT ?3"
                ))?;
                let mut rows = stmt.query(params![
                    filter.flow.as_ref().map(FlowId::as_str),
                    state,
                    limit_of(filter.limit)
                ])?;
                let mut out = Vec::new();
                while let Some(r) = rows.next()? {
                    out.push(read_run(tx, r)?);
                }
                Ok(out)
            })
        })
    }

    fn save_context<'a>(
        &'a self,
        run: &'a RunId,
        ctx: RunContext,
    ) -> BoxFuture<'a, Result<(), FlowErr>> {
        Box::pin(async move {
            let (p, v, o) = context_texts(&ctx)?;
            self.tx(|tx| {
                if state_of_run(tx, run)?.is_terminal() {
                    return Err(FlowErr::Conflict.into());
                }
                tx.sqlite().execute(
                    "INSERT OR REPLACE INTO flow_run_context (run_id, payload, vars_json, \
                     outputs_json) VALUES (?1, ?2, ?3, ?4)",
                    params![run.as_str(), p, v, o],
                )?;
                Ok(())
            })?;
            // A replaced context leaves its old bytes in the log until it is truncated.
            self.scrub_after(true);
            Ok(())
        })
    }

    fn load_context<'a>(
        &'a self,
        run: &'a RunId,
    ) -> BoxFuture<'a, Result<Option<RunContext>, FlowErr>> {
        Box::pin(async move {
            self.rd(|tx| {
                let row: Option<(String, String, String)> = tx
                    .sqlite()
                    .query_row(
                        "SELECT payload, vars_json, outputs_json FROM flow_run_context \
                         WHERE run_id = ?1",
                        params![run.as_str()],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .optional()?;
                row.map(|(p, v, o)| Ok(RunContext::new(json_of(&p)?, json_of(&v)?, json_of(&o)?)))
                    .transpose()
            })
        })
    }

    fn ledger_add<'a>(
        &'a self,
        flow: &'a FlowId,
        at: Timestamp,
        delta: i64,
    ) -> BoxFuture<'a, Result<(), FlowErr>> {
        Box::pin(async move {
            if delta.unsigned_abs() > MAX_LEDGER_DELTA.unsigned_abs() {
                return Err(FlowErr::Invalid { what: "delta" });
            }
            self.tx(|tx| {
                if count(tx, "SELECT count(*) FROM print_ledger")? >= MAX_LEDGER_ROWS {
                    return Err(FlowErr::Full.into());
                }
                tx.sqlite().execute(
                    "INSERT INTO print_ledger (flow_id, at, delta) VALUES (?1, ?2, ?3)",
                    params![flow.as_str(), at.as_millis(), delta],
                )?;
                Ok(())
            })
        })
    }

    fn ledger_sum<'a>(
        &'a self,
        flow: Option<&'a FlowId>,
        window: LedgerWindow,
    ) -> BoxFuture<'a, Result<u64, FlowErr>> {
        Box::pin(async move {
            self.rd(|tx| {
                let sum: i64 = tx.sqlite().query_row(
                    "SELECT COALESCE(SUM(delta), 0) FROM print_ledger \
                     WHERE (?1 IS NULL OR flow_id = ?1) AND at >= ?2 AND at < ?3",
                    params![
                        flow.map(FlowId::as_str),
                        window.since.as_millis(),
                        window.until.as_millis()
                    ],
                    |r| r.get(0),
                )?;
                Ok(u64::try_from(sum.max(0)).unwrap_or(0))
            })
        })
    }

    fn append_audit<'a>(&'a self, event: AuditEvent) -> BoxFuture<'a, Result<(), FlowErr>> {
        Box::pin(async move { self.tx(|tx| audit_in(tx, &event)) })
    }

    fn list_audit<'a>(
        &'a self,
        filter: &'a AuditFilter,
    ) -> BoxFuture<'a, Result<Vec<AuditEvent>, FlowErr>> {
        Box::pin(async move {
            self.rd(|tx| {
                let mut stmt = tx.sqlite().prepare(
                    "SELECT at, kind, actor_kind, actor_label, flow_id, run_id, revision, \
                     detail, connection FROM flow_audit \
                     WHERE (?1 IS NULL OR flow_id = ?1) AND (?2 IS NULL OR run_id = ?2) \
                     ORDER BY id DESC LIMIT ?3",
                )?;
                let mut rows = stmt.query(params![
                    filter.flow.as_ref().map(FlowId::as_str),
                    filter.run.as_ref().map(RunId::as_str),
                    limit_of(filter.limit)
                ])?;
                let bad = || FlowErr::Corrupt;
                let mut out = Vec::new();
                while let Some(r) = rows.next()? {
                    let mut e = AuditEvent::new(
                        Timestamp::from_millis(r.get(0)?),
                        audit_of(&r.get::<_, String>(1)?)?,
                        actor_of(
                            &r.get::<_, String>(2)?,
                            r.get::<_, Option<String>>(3)?.as_deref(),
                        )?,
                    );
                    e.flow = r
                        .get::<_, Option<String>>(4)?
                        .map(|s| FlowId::parse(&s).ok_or_else(bad))
                        .transpose()?;
                    e.run = r
                        .get::<_, Option<String>>(5)?
                        .map(|s| RunId::parse(&s).ok_or_else(bad))
                        .transpose()?;
                    e.revision = r
                        .get::<_, Option<i64>>(6)?
                        .map(|n| u32::try_from(n).map_err(|_| bad()))
                        .transpose()?;
                    e.detail = r.get::<_, Option<String>>(7)?.map(|s| intern(&s));
                    e.connection = r.get(8)?;
                    out.push(e);
                }
                Ok(out)
            })
        })
    }

    fn prune<'a>(&'a self, cutoffs: PruneCutoffs) -> BoxFuture<'a, Result<PruneReport, FlowErr>> {
        Box::pin(async move {
            let rep = self.tx(|tx| prune_in(tx, &cutoffs))?;
            let removed = rep.runs + rep.audit + rep.ledger + rep.claims + rep.applied > 0;
            self.scrub_after(removed);
            Ok(rep)
        })
    }

    fn unfinished<'a>(&'a self) -> BoxFuture<'a, Result<Vec<RunId>, FlowErr>> {
        Box::pin(async move {
            self.rd(|tx| {
                let mut stmt = tx.sqlite().prepare(&format!(
                    "SELECT run_id FROM flow_runs WHERE state NOT IN {TERMINAL} \
                     ORDER BY created_at, run_id LIMIT ?1"
                ))?;
                let limit = i64::try_from(limits::MAX_UNFINISHED).unwrap_or(i64::MAX);
                let ids: Vec<String> = stmt
                    .query_map(params![limit], |r| r.get(0))?
                    .collect::<Result<_, _>>()?;
                ids.iter()
                    .map(|s| RunId::parse(s).ok_or_else(|| FlowErr::Corrupt.into()))
                    .collect()
            })
        })
    }
}

/// Writes one flow audit row in the caller's transaction (ids, names, revisions and fixed
/// codes only; anything else is refused).
pub(super) fn audit_in(tx: &Tx<'_>, event: &AuditEvent) -> R<()> {
    let kind = audit_text(event.kind)?;
    let (actor_kind, actor_label) = actor_cols(&event.actor)?;
    let detail_ok = event.detail.is_none_or(is_code);
    let conn_ok = event.connection.as_deref().is_none_or(is_code);
    if !detail_ok || !conn_ok {
        return Err(FlowErr::Invalid {
            what: "audit field",
        }
        .into());
    }
    tx.sqlite().execute(
        "INSERT INTO flow_audit (at, kind, actor_kind, actor_label, flow_id, run_id, \
         revision, detail, connection) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            event.at.as_millis(),
            kind,
            actor_kind,
            actor_label,
            event.flow.as_ref().map(FlowId::as_str),
            event.run.as_ref().map(RunId::as_str),
            event.revision,
            event.detail,
            event.connection,
        ],
    )?;
    Ok(())
}

fn prune_in(tx: &Tx<'_>, c: &PruneCutoffs) -> R<PruneReport> {
    let t = tx.sqlite();
    let mut rep = PruneReport::default();
    let mut budget = if c.max_rows == 0 {
        limits::MAX_PRUNE_ROWS
    } else {
        c.max_rows.min(limits::MAX_PRUNE_ROWS)
    };
    let take = |budget: &mut usize, n: usize| {
        *budget = budget.saturating_sub(n);
    };
    let b = |budget: usize| i64::try_from(budget).unwrap_or(i64::MAX);
    // A claim or applied version whose run is not finished is never pruned: a late
    // redelivery must not start a second run for it.
    if let Some(before) = c.claims_before {
        let n = t.execute(
            &format!(
                "UPDATE flow_runs SET dedupe_key = NULL, claimed_at = NULL WHERE run_id IN \
                 (SELECT run_id FROM flow_runs WHERE dedupe_key IS NOT NULL AND claimed_at < ?1 \
                  AND state IN {TERMINAL} ORDER BY claimed_at, run_id LIMIT ?2)"
            ),
            params![before.as_millis(), b(budget)],
        )?;
        rep.claims = n;
        take(&mut budget, n);
    }
    if let Some(before) = c.applied_before {
        let n = t.execute(
            &format!(
                "DELETE FROM flow_applied_versions WHERE (flow_id, business_key) IN \
                 (SELECT a.flow_id, a.business_key FROM flow_applied_versions a \
                  JOIN flow_runs r ON r.run_id = a.run_id \
                  WHERE a.applied_at < ?1 AND r.state IN {TERMINAL} \
                  ORDER BY a.applied_at LIMIT ?2)"
            ),
            params![before.as_millis(), b(budget)],
        )?;
        rep.applied = n;
        take(&mut budget, n);
    }
    if c.runs_before.is_some() || c.dry_runs_before.is_some() || c.keep_runs_per_flow.is_some() {
        // A run still named by a claim or an applied version stays, so a redelivery cannot
        // print again after its run was pruned.
        let mut stmt = t.prepare(&format!(
            "SELECT r.run_id, r.flow_id, r.mode, r.ended_at FROM flow_runs r \
             WHERE r.state IN {TERMINAL} AND r.dedupe_key IS NULL \
             AND NOT EXISTS (SELECT 1 FROM flow_applied_versions a WHERE a.run_id = r.run_id) \
             ORDER BY r.ended_at DESC, r.run_id DESC"
        ))?;
        let cand: Vec<(String, String, String, Option<i64>)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<Result<_, _>>()?;
        drop(stmt);
        let mut rank: HashMap<&str, usize> = HashMap::new();
        let mut gone: Vec<(&str, bool)> = Vec::new();
        for (id, flow, mode, ended) in &cand {
            let dry = mode == "dry";
            let n = if dry {
                0
            } else {
                let c = rank.entry(flow.as_str()).or_default();
                *c += 1;
                *c
            };
            let cut = if dry {
                c.dry_runs_before
            } else {
                c.runs_before
            };
            let by_age = cut.is_some_and(|x| ended.is_some_and(|e| e < x.as_millis()));
            let by_count = !dry && c.keep_runs_per_flow.is_some_and(|k| n > k);
            if by_age || by_count {
                gone.push((id.as_str(), dry));
            }
        }
        gone.truncate(budget);
        for (id, dry) in &gone {
            t.execute("DELETE FROM flow_runs WHERE run_id = ?1", params![id])?;
            rep.dry_runs += usize::from(*dry);
        }
        rep.runs = gone.len();
        take(&mut budget, gone.len());
    }
    if let Some(before) = c.ledger_before {
        let n = t.execute(
            "DELETE FROM print_ledger WHERE id IN \
             (SELECT id FROM print_ledger WHERE at < ?1 ORDER BY id LIMIT ?2)",
            params![before.as_millis(), b(budget)],
        )?;
        rep.ledger = n;
        take(&mut budget, n);
    }
    if let Some(before) = c.audit_before {
        let keep = i64::try_from(c.keep_audit_per_flow.unwrap_or(0)).unwrap_or(i64::MAX);
        let n = t.execute(
            "DELETE FROM flow_audit WHERE id IN (SELECT id FROM \
             (SELECT id, at, flow_id, ROW_NUMBER() OVER \
                (PARTITION BY flow_id ORDER BY id DESC) AS rn FROM flow_audit) \
             WHERE at < ?1 AND (flow_id IS NULL OR rn > ?2) ORDER BY id LIMIT ?3)",
            params![before.as_millis(), keep, b(budget)],
        )?;
        rep.audit = n;
    }
    Ok(rep)
}
