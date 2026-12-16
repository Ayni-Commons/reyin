//! Runs: ids, keys, the run record and the [`RunStore`] trait.

use std::fmt;

use serde_json::Value;

use super::{
    ActionErrorCode, AuditEvent, AuditFilter, BatchRef, BoxFuture, EventVersion, StoreError,
    Timestamp, is_key, is_label, payload_fits,
};
use crate::ids::{FlowId, StepId, is_slug};
use crate::limits;

/// A run id: `[a-z0-9][a-z0-9-]{0,63}`. The engine makes them.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RunId(String);

impl RunId {
    /// Parses a run id; `None` when it does not follow the grammar.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        is_slug(s, limits::MAX_FLOW_ID).then(|| Self(s.to_owned()))
    }

    /// The text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RunId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The batch idempotency key of a print step: `flow:<run id>:<step id>` (1 to 128
/// characters of `[A-Za-z0-9._:-]`). Stable across retries and restarts.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BatchKey(String);

impl BatchKey {
    /// The key of a step of a run.
    #[must_use]
    pub fn new(run: &RunId, step: &StepId) -> Self {
        Self(format!("flow:{}:{}", run.as_str(), step.as_str()))
    }

    /// Parses a key from text; `None` outside the grammar.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        let ok = !s.is_empty()
            && s.len() <= limits::MAX_BATCH_KEY
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b':' | b'-'));
        ok.then(|| Self(s.to_owned()))
    }

    /// The text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The key sent as `Idempotency-Key` and used by other executors (`rf1-` and 32
/// lower-case base 32 characters, at most 40). The engine computes it; this type only
/// holds a value that follows the grammar.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct IdemKey(String);

impl IdemKey {
    /// Parses a key; `None` outside the grammar.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        let ok = s.starts_with("rf1-")
            && s.len() <= limits::MAX_IDEM_KEY
            && s.bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-');
        ok.then(|| Self(s.to_owned()))
    }

    /// The text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A label for an actor: `[a-z0-9][a-z0-9_.-]{0,31}`. Never a token value.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Label(String);

impl Label {
    /// Parses a label; `None` outside the grammar.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        is_label(s, limits::MAX_ACTOR_LABEL).then(|| Self(s.to_owned()))
    }

    /// The text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Who did something. Never carries a token value, only the label of the token.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Actor {
    /// The engine itself (a schedule tick, a recovery).
    System,
    /// A person at this machine.
    Local {
        /// A short label.
        label: Label,
    },
    /// The control API, by the label of its token (`control` in v1).
    Api {
        /// The token's label.
        token_name: Label,
    },
}

/// Live or dry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RunMode {
    /// Real calls and prints.
    Live,
    /// Nothing leaves the machine and nothing prints.
    Dry,
}

/// The state of a run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RunState {
    /// Waiting for a slot.
    Queued,
    /// Executing.
    Running,
    /// Waiting for a local confirmation (a print cap).
    AwaitingConfirmation,
    /// Finished well.
    Succeeded,
    /// Finished with a failure.
    Failed,
    /// Cancelled.
    Cancelled,
    /// Ran past the run timeout.
    TimedOut,
    /// Found running at start; waits for recovery or a person.
    Interrupted,
}

impl RunState {
    /// Whether the run is over: nothing changes it any more.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Succeeded | Self::Failed | Self::Cancelled | Self::TimedOut
        )
    }
}

/// One list of the states generates both [`RunState::ALL`] and an exhaustive match without a
/// wildcard: a variant added to the enum and not to this list stops the crate from compiling (in
/// tests), and a state in the list cannot be missing from `ALL`, because `ALL` is built from it.
macro_rules! run_states {
    (@unit $v:ident) => {
        ()
    };
    ($($v:ident),+ $(,)?) => {
        impl RunState {
            /// Every state, in the order of the declaration. A reader that must visit each state
            /// (the service's history by state) loops over this, so a new state is visited without
            /// a second list to edit.
            pub const ALL: [Self; <[()]>::len(&[$(run_states!(@unit $v)),+])] = [$(Self::$v),+];
        }

        /// The exhaustive match: no wildcard, built from the same list.
        #[cfg(test)]
        const fn every_state_is_listed(state: RunState) {
            match state {
                $(RunState::$v => {}),+
            }
        }
    };
}

run_states!(
    Queued,
    Running,
    AwaitingConfirmation,
    Succeeded,
    Failed,
    Cancelled,
    TimedOut,
    Interrupted,
);

/// The state of a step.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum StepState {
    /// Not reached.
    Pending,
    /// Executing.
    Running,
    /// Finished well.
    Succeeded,
    /// Finished with a failure.
    Failed,
    /// Not run.
    Skipped,
    /// Cancelled.
    Cancelled,
    /// Found running at start.
    Interrupted,
}

/// Why a step did not run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SkipReason {
    /// Its `when` was false.
    ConditionFalse,
    /// An earlier step failed with `on_error: skip`.
    OnErrorSkip,
    /// The run stopped before it.
    RunStopped,
}

/// How an attempt ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum AttemptOutcome {
    /// Finished well.
    Succeeded,
    /// Failed.
    Failed,
    /// Timed out.
    TimedOut,
    /// Cancelled.
    Cancelled,
    /// Found running at start.
    Interrupted,
}

/// One attempt of a step.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct AttemptInfo {
    /// The attempt number, from 1.
    pub n: u8,
    /// When it started.
    pub started_at: Timestamp,
    /// When it ended.
    pub ended_at: Option<Timestamp>,
    /// How it ended.
    pub outcome: AttemptOutcome,
    /// The error class, if it failed.
    pub error_code: Option<ActionErrorCode>,
    /// The backoff waited before it.
    pub waited_before_ms: u32,
}

impl AttemptInfo {
    /// An attempt record, for a store that reads one back.
    #[must_use]
    pub fn new(
        n: u8,
        started_at: Timestamp,
        ended_at: Option<Timestamp>,
        outcome: AttemptOutcome,
        error_code: Option<ActionErrorCode>,
        waited_before_ms: u32,
    ) -> Self {
        Self {
            n,
            started_at,
            ended_at,
            outcome,
            error_code,
            waited_before_ms,
        }
    }
}

/// A step of a run.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct StepInfo {
    /// The step id.
    pub id: StepId,
    /// Its state.
    pub state: StepState,
    /// Its attempts (at most 5).
    pub attempts: Vec<AttemptInfo>,
    /// A redacted excerpt of its output (at most [`limits::MAX_EXCERPT_BYTES`]).
    pub output_excerpt: Option<Value>,
    /// Why it was skipped.
    pub skipped_reason: Option<SkipReason>,
    /// Items processed, for a step over rows.
    pub items: Option<u16>,
}

impl StepInfo {
    /// A pending step.
    #[must_use]
    pub fn new(id: StepId, state: StepState) -> Self {
        Self {
            id,
            state,
            attempts: Vec::new(),
            output_excerpt: None,
            skipped_reason: None,
            items: None,
        }
    }
}

/// Why a run failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FailureCode {
    /// A step failed.
    StepFailed,
    /// The run timed out.
    Timeout,
    /// A driver is not safe for unattended data.
    UnsafeDriver,
    /// An output was over the limit.
    OutputTooLarge,
    /// A value a step needed was missing.
    MissingValue,
    /// Cancelled.
    Cancelled,
    /// An internal error.
    Internal,
    /// A print step holds a raw printer-command element; automation prints none.
    RawElementRefused,
    /// The driver could not count the physical labels of a print step, so no cap could be
    /// checked and nothing was printed.
    PrintCountUnknown,
    /// A request would send a field the host does not mark exportable.
    FieldNotExportable,
    /// The run was `Interrupted` and nobody decided within 24 hours, so `prune` ended it and
    /// deleted its stored context.
    DecisionExpired,
    /// A print step ran on a host without a batch service: the setting that turns it on is
    /// named in the message.
    PrintDisabled,
}

impl FailureCode {
    /// A fixed sentence for the code. A failure never carries free text, so a value
    /// cannot reach history through it.
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::StepFailed => "a step failed",
            Self::Timeout => "the run timed out",
            Self::UnsafeDriver => "the printer driver is not safe for unattended data",
            Self::OutputTooLarge => "a step output was too large",
            Self::MissingValue => "a required value was missing",
            Self::Cancelled => "the run was cancelled",
            Self::Internal => "an internal error",
            Self::RawElementRefused => "a raw printer-command element is not allowed",
            Self::PrintCountUnknown => "the number of labels to print is unknown",
            Self::FieldNotExportable => "a field may not leave this machine",
            Self::DecisionExpired => "nobody decided on the interrupted run in time",
            Self::PrintDisabled => {
                "batch printing is off: set [batch] enabled = true in the daemon configuration"
            }
        }
    }
}

/// How a run failed: the step and a code, and nothing else.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RunFailure {
    /// The step, if one.
    pub step: Option<StepId>,
    /// The code.
    pub code: FailureCode,
}

impl RunFailure {
    /// A failure.
    #[must_use]
    pub const fn new(step: Option<StepId>, code: FailureCode) -> Self {
        Self { step, code }
    }

    /// The fixed sentence of the code.
    #[must_use]
    pub const fn message(&self) -> &'static str {
        self.code.message()
    }
}

/// A run, as stored.
#[derive(Clone, PartialEq)]
#[non_exhaustive]
pub struct RunInfo {
    /// The run id.
    pub id: RunId,
    /// The flow.
    pub flow: FlowId,
    /// The flow revision that matched.
    pub revision: u32,
    /// The hash of the definition.
    pub definition_hash: [u8; 32],
    /// Live or dry.
    pub mode: RunMode,
    /// The state.
    pub state: RunState,
    /// When the state last changed (the `at` of the last state call, or the creation).
    pub state_at: Timestamp,
    /// When it was created.
    pub created_at: Timestamp,
    /// When it started running.
    pub started_at: Option<Timestamp>,
    /// When it ended.
    pub ended_at: Option<Timestamp>,
    /// Its steps.
    pub steps: Vec<StepInfo>,
    /// Why it failed.
    pub failure: Option<RunFailure>,
    /// Labels printed.
    pub prints: u32,
    /// SHA-256 of the canonical payload.
    pub payload_digest: [u8; 32],
    /// A redacted excerpt of the payload (shape only, at most 2 KiB).
    pub payload_excerpt: Value,
    /// Who started it.
    pub actor: Actor,
    /// The batches it created.
    pub batches: Vec<BatchRef>,
}

impl RunInfo {
    /// The record of a run just created: `Queued`, no steps, nothing printed. Every store
    /// builds the first record of a run through this, so they agree on its shape.
    #[must_use]
    pub fn queued(n: NewRun) -> Self {
        Self {
            id: n.id,
            flow: n.flow,
            revision: n.revision,
            definition_hash: n.definition_hash,
            mode: n.mode,
            state: RunState::Queued,
            state_at: n.created_at,
            created_at: n.created_at,
            started_at: None,
            ended_at: None,
            steps: Vec::new(),
            failure: None,
            prints: 0,
            payload_digest: n.payload_digest,
            payload_excerpt: n.payload_excerpt,
            actor: n.actor,
            batches: Vec::new(),
        }
    }
}

impl fmt::Debug for RunInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunInfo")
            .field("id", &self.id)
            .field("flow", &self.flow)
            .field("revision", &self.revision)
            .field("mode", &self.mode)
            .field("state", &self.state)
            .field("steps", &self.steps.len())
            .field("prints", &self.prints)
            .finish_non_exhaustive()
    }
}

/// A run to create.
#[derive(Clone, PartialEq)]
#[non_exhaustive]
pub struct NewRun {
    /// The id the engine made.
    pub id: RunId,
    /// The flow; must equal the `flow_id` of the claim call.
    pub flow: FlowId,
    /// The flow revision.
    pub revision: u32,
    /// The hash of the definition.
    pub definition_hash: [u8; 32],
    /// Live or dry.
    pub mode: RunMode,
    /// Who started it.
    pub actor: Actor,
    /// The creation time; also the time of the claim and of the applied version.
    pub created_at: Timestamp,
    /// SHA-256 of the canonical payload.
    pub payload_digest: [u8; 32],
    /// A redacted excerpt of the payload.
    pub payload_excerpt: Value,
    /// The resume context to store **in the same transaction as the claim**, so a run that
    /// waits `Queued` across a restart can still be resumed once the delivery's body is gone
    /// (the engine copies the payload here at hand-off, HK-I10). `None` stores none; the run
    /// then saves its context on its first flush.
    pub context: Option<RunContext>,
}

impl NewRun {
    /// A run to create, with an empty excerpt.
    #[must_use]
    pub fn new(
        id: RunId,
        flow: FlowId,
        revision: u32,
        mode: RunMode,
        actor: Actor,
        created_at: Timestamp,
    ) -> Self {
        Self {
            id,
            flow,
            revision,
            definition_hash: [0; 32],
            mode,
            actor,
            created_at,
            payload_digest: [0; 32],
            payload_excerpt: Value::Null,
            context: None,
        }
    }

    /// Sets the context the claim stores (see [`NewRun::context`]).
    #[must_use]
    pub fn with_context(mut self, ctx: RunContext) -> Self {
        self.context = Some(ctx);
        self
    }

    pub(crate) fn check(&self) -> Result<(), StoreError> {
        if !payload_fits(&self.payload_excerpt, limits::MAX_EXCERPT_BYTES) {
            return Err(StoreError::Invalid {
                what: "payload excerpt",
            });
        }
        if let Some(c) = &self.context {
            c.check()?;
        }
        Ok(())
    }
}

impl fmt::Debug for NewRun {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewRun")
            .field("id", &self.id)
            .field("flow", &self.flow)
            .field("revision", &self.revision)
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

/// The result of `begin_run_claiming`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ClaimOutcome {
    /// A new run was created (the id of `new_run`).
    Created(RunId),
    /// The dedupe key was already claimed; this is the run that holds the claim.
    Existing(RunId),
    /// The business key exists with an equal, newer or unknown version: no run.
    Stale,
}

/// The data a run needs to resume (spec section 6.6). Deleted when the run ends.
/// `Debug` prints sizes only.
#[derive(Clone, PartialEq)]
#[non_exhaustive]
pub struct RunContext {
    /// A copy of the trigger payload (at most [`limits::MAX_CONTEXT_PAYLOAD_BYTES`]).
    pub payload: Value,
    /// The variables (at most [`limits::MAX_CONTEXT_PART_BYTES`]).
    pub vars: Value,
    /// The finished steps' outputs (at most [`limits::MAX_CONTEXT_PART_BYTES`] per step
    /// and 4 MiB in all, estimated).
    pub outputs: Value,
}

impl RunContext {
    /// A context.
    #[must_use]
    pub fn new(payload: Value, vars: Value, outputs: Value) -> Self {
        Self {
            payload,
            vars,
            outputs,
        }
    }

    pub(crate) fn check(&self) -> Result<(), StoreError> {
        let ok = payload_fits(&self.payload, limits::MAX_CONTEXT_PAYLOAD_BYTES)
            && payload_fits(&self.vars, limits::MAX_CONTEXT_PART_BYTES)
            && payload_fits(&self.outputs, 16 * limits::MAX_CONTEXT_PART_BYTES);
        if ok {
            Ok(())
        } else {
            Err(StoreError::Invalid {
                what: "run context",
            })
        }
    }
}

impl fmt::Debug for RunContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RunContext(<redacted>)")
    }
}

/// A filter for `list_runs`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct RunFilter {
    /// Only this flow.
    pub flow: Option<FlowId>,
    /// Only this state.
    pub state: Option<RunState>,
    /// At most this many rows (0 means the maximum, [`limits::MAX_LIST_ROWS`]).
    pub limit: usize,
}

impl RunFilter {
    /// A filter that matches every run.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Only this flow.
    #[must_use]
    pub fn flow(mut self, flow: FlowId) -> Self {
        self.flow = Some(flow);
        self
    }

    /// Only this state.
    #[must_use]
    pub fn state(mut self, state: RunState) -> Self {
        self.state = Some(state);
        self
    }

    /// At most this many rows.
    #[must_use]
    pub fn limit(mut self, limit: usize) -> Self {
        self.limit = limit;
        self
    }
}

/// A time window for the print ledger: `since <= at < until`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LedgerWindow {
    /// First instant included.
    pub since: Timestamp,
    /// First instant excluded.
    pub until: Timestamp,
}

/// Cut-off times for `prune`: rows older than the time are removed. A run that is not
/// terminal is never removed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct PruneCutoffs {
    /// Dedupe claims older than this.
    pub claims_before: Option<Timestamp>,
    /// Applied-version rows older than this.
    pub applied_before: Option<Timestamp>,
    /// Terminal runs that ended before this.
    pub runs_before: Option<Timestamp>,
    /// Audit rows older than this.
    pub audit_before: Option<Timestamp>,
    /// Ledger rows older than this.
    pub ledger_before: Option<Timestamp>,
    /// Terminal dry runs that ended before this (dry runs keep their own, shorter period).
    pub dry_runs_before: Option<Timestamp>,
    /// Terminal live runs beyond the newest this many of each flow are removed too.
    pub keep_runs_per_flow: Option<usize>,
    /// Audit rows of a flow are never pruned below its newest this many.
    pub keep_audit_per_flow: Option<usize>,
    /// At most this many rows are removed in one call (0 means
    /// [`limits::MAX_PRUNE_ROWS`]).
    pub max_rows: usize,
}

impl PruneCutoffs {
    /// No cut-off: `prune` removes nothing.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the cut-off of dedupe claims.
    #[must_use]
    pub fn claims_before(mut self, t: Timestamp) -> Self {
        self.claims_before = Some(t);
        self
    }

    /// Sets the cut-off of applied-version rows.
    #[must_use]
    pub fn applied_before(mut self, t: Timestamp) -> Self {
        self.applied_before = Some(t);
        self
    }

    /// Sets the cut-off of finished runs.
    #[must_use]
    pub fn runs_before(mut self, t: Timestamp) -> Self {
        self.runs_before = Some(t);
        self
    }

    /// Sets the cut-off of audit rows.
    #[must_use]
    pub fn audit_before(mut self, t: Timestamp) -> Self {
        self.audit_before = Some(t);
        self
    }

    /// Sets the cut-off of dry runs.
    #[must_use]
    pub fn dry_runs_before(mut self, t: Timestamp) -> Self {
        self.dry_runs_before = Some(t);
        self
    }

    /// Keeps at most this many live runs per flow.
    #[must_use]
    pub fn keep_runs_per_flow(mut self, n: usize) -> Self {
        self.keep_runs_per_flow = Some(n);
        self
    }

    /// Never prunes a flow's audit rows below its newest `n`.
    #[must_use]
    pub fn keep_audit_per_flow(mut self, n: usize) -> Self {
        self.keep_audit_per_flow = Some(n);
        self
    }

    /// Bounds the rows removed in one call.
    #[must_use]
    pub fn max_rows(mut self, n: usize) -> Self {
        self.max_rows = n;
        self
    }

    /// Sets the cut-off of ledger rows.
    #[must_use]
    pub fn ledger_before(mut self, t: Timestamp) -> Self {
        self.ledger_before = Some(t);
        self
    }
}

/// What `prune` removed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct PruneReport {
    /// Claims removed.
    pub claims: usize,
    /// Applied-version rows removed.
    pub applied: usize,
    /// Runs removed.
    pub runs: usize,
    /// Audit rows removed.
    pub audit: usize,
    /// Ledger rows removed.
    pub ledger: usize,
    /// Dry runs removed (also counted in `runs`).
    pub dry_runs: usize,
}

pub(crate) fn check_keys(dedupe: Option<&str>, business: Option<&str>) -> Result<(), StoreError> {
    if dedupe.is_none_or(is_key) && business.is_none_or(is_key) {
        Ok(())
    } else {
        Err(StoreError::Invalid { what: "key" })
    }
}

/// The store of runs, claims, run contexts, the print ledger and audit rows. The
/// SQLite implementation in the facade and the in-memory one of the `testing` feature
/// pass the same conformance tests.
///
/// Methods without a default body are the ones the engine cannot work without; the
/// others fail closed with [`StoreError::Unsupported`] until an implementation provides
/// them. A method added later always has a default body.
pub trait RunStore: Send + Sync {
    /// Atomically claims the event and creates the run, in one transaction:
    ///
    /// 1. `dedupe_key` already claimed for this flow: `Existing(run)`; nothing changes.
    /// 2. `business_key` already applied for this flow: when the stored version and
    ///    `version` both exist and `version` is strictly greater, the run is created and
    ///    the applied version updated; in every other case `Stale` (an equal, older,
    ///    missing or unknown version creates no run).
    /// 3. Otherwise the claim, the applied-version row and the run row are written
    ///    together and `Created(new_run.id)` is returned. All of it or none of it, even
    ///    if the caller is dropped, the call fails or the process stops half way.
    ///
    /// A `version` without a `business_key` is [`StoreError::Invalid`]. A stored version
    /// that is unknown (`None`) against an event that has one gives `Stale`, and so does
    /// the reverse: two versions are compared only when both exist.
    ///
    /// Two concurrent calls with the same keys: exactly one creates. The claim and the
    /// applied version stay when the run later fails: a redelivery cannot print twice,
    /// only a person re-runs a failed run.
    ///
    /// # Errors
    ///
    /// [`StoreError`]. `flow_id` must equal `new_run.flow`; keys are 1 to
    /// [`limits::MAX_EVENT_KEY_BYTES`] bytes without control characters.
    fn begin_run_claiming<'a>(
        &'a self,
        flow_id: &'a FlowId,
        dedupe_key: Option<&'a str>,
        business_key: Option<&'a str>,
        version: Option<EventVersion>,
        new_run: NewRun,
    ) -> BoxFuture<'a, Result<ClaimOutcome, StoreError>>;

    /// Moves a run to a state that is not terminal (`Running` sets `started_at`). A
    /// terminal run cannot move: [`StoreError::Conflict`].
    fn set_run_state<'a>(
        &'a self,
        run: &'a RunId,
        state: RunState,
        at: Timestamp,
    ) -> BoxFuture<'a, Result<(), StoreError>> {
        let _ = (run, state, at);
        Box::pin(async { Err(StoreError::Unsupported) })
    }

    /// Adds or replaces a step of a run (by step id; at most 50 steps).
    fn update_step<'a>(
        &'a self,
        run: &'a RunId,
        step: StepInfo,
    ) -> BoxFuture<'a, Result<(), StoreError>>;

    /// Ends a run in a terminal state and, in the same transaction, deletes its resume
    /// context. Does **not** release the dedupe claim or the applied version, whatever
    /// the state. Finishing a finished run is [`StoreError::Conflict`].
    fn finish_run<'a>(
        &'a self,
        run: &'a RunId,
        state: RunState,
        failure: Option<RunFailure>,
        prints: u32,
        batches: Vec<BatchRef>,
        at: Timestamp,
    ) -> BoxFuture<'a, Result<(), StoreError>>;

    /// One run.
    fn get_run<'a>(&'a self, run: &'a RunId) -> BoxFuture<'a, Result<Option<RunInfo>, StoreError>>;

    /// Runs, newest first. The default refuses.
    fn list_runs<'a>(
        &'a self,
        filter: &'a RunFilter,
    ) -> BoxFuture<'a, Result<Vec<RunInfo>, StoreError>> {
        let _ = filter;
        Box::pin(async { Err(StoreError::Unsupported) })
    }

    /// Stores the resume context of a run that is not terminal.
    fn save_context<'a>(
        &'a self,
        run: &'a RunId,
        ctx: RunContext,
    ) -> BoxFuture<'a, Result<(), StoreError>>;

    /// Loads the resume context; `None` once the run ended.
    fn load_context<'a>(
        &'a self,
        run: &'a RunId,
    ) -> BoxFuture<'a, Result<Option<RunContext>, StoreError>>;

    /// Adds `delta` labels (negative to take back a reservation) to the print ledger of
    /// a flow at time `at`.
    fn ledger_add<'a>(
        &'a self,
        flow: &'a FlowId,
        at: Timestamp,
        delta: i64,
    ) -> BoxFuture<'a, Result<(), StoreError>>;

    /// The labels in the window, for one flow or (with `None`) for all; never negative.
    fn ledger_sum<'a>(
        &'a self,
        flow: Option<&'a FlowId>,
        window: LedgerWindow,
    ) -> BoxFuture<'a, Result<u64, StoreError>>;

    /// Appends an audit row (ids, names, revisions and codes only).
    fn append_audit<'a>(&'a self, event: AuditEvent) -> BoxFuture<'a, Result<(), StoreError>>;

    /// Audit rows, newest first. The default refuses.
    fn list_audit<'a>(
        &'a self,
        filter: &'a AuditFilter,
    ) -> BoxFuture<'a, Result<Vec<AuditEvent>, StoreError>> {
        let _ = filter;
        Box::pin(async { Err(StoreError::Unsupported) })
    }

    /// Removes old rows. The default refuses.
    fn prune<'a>(
        &'a self,
        cutoffs: PruneCutoffs,
    ) -> BoxFuture<'a, Result<PruneReport, StoreError>> {
        let _ = cutoffs;
        Box::pin(async { Err(StoreError::Unsupported) })
    }

    /// Ids of runs that are not terminal, oldest first, at most
    /// [`limits::MAX_UNFINISHED`].
    fn unfinished<'a>(&'a self) -> BoxFuture<'a, Result<Vec<RunId>, StoreError>>;
}

#[cfg(test)]
mod all_states_tests {
    use super::{RunState, every_state_is_listed};

    #[test]
    fn all_lists_every_state_once() {
        // `every_state_is_listed` is the compile-time half: it is generated from the list that builds
        // `ALL`, and it has no wildcard.
        for state in RunState::ALL {
            every_state_is_listed(state);
        }
        for (at, state) in RunState::ALL.iter().enumerate() {
            assert!(!RunState::ALL[..at].contains(state), "{state:?} twice");
        }
        assert_eq!(RunState::ALL.len(), 8);
    }
}
