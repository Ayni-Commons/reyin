//! Action executors and what they get and give back.

use std::fmt;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::watch;

use super::{BatchKey, BatchRef, BoxFuture, IdemKey, RunId, RunMode, SecretStore, Timestamp};
use crate::ids::{FlowId, StepId};

/// The sending side of a cancellation: [`CancelSource::cancel`] wakes every token.
#[derive(Debug)]
pub struct CancelSource(watch::Sender<bool>);

/// The receiving side: a cheap clone that an executor awaits. Wraps `tokio::sync::watch`.
#[derive(Clone, Debug)]
pub struct CancelToken(watch::Receiver<bool>);

impl CancelSource {
    /// A source and its first token.
    #[must_use]
    pub fn new() -> (Self, CancelToken) {
        let (tx, rx) = watch::channel(false);
        (Self(tx), CancelToken(rx))
    }

    /// Cancels. Idempotent.
    pub fn cancel(&self) {
        self.0.send_replace(true);
    }

    /// Another token for the same source.
    #[must_use]
    pub fn token(&self) -> CancelToken {
        CancelToken(self.0.subscribe())
    }
}

impl CancelToken {
    /// A token that is never cancelled.
    #[must_use]
    pub fn never() -> Self {
        // One sender for the whole process, never used to cancel, so `cancelled` stays
        // pending instead of ending.
        static NEVER: OnceLock<watch::Sender<bool>> = OnceLock::new();
        Self(NEVER.get_or_init(|| watch::channel(false).0).subscribe())
    }

    /// Whether the source cancelled.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        *self.0.borrow()
    }

    /// Completes when the source cancels. If the source is dropped without cancelling,
    /// nothing can cancel any more and this never completes.
    pub async fn cancelled(&self) {
        let mut rx = self.0.clone();
        if rx.wait_for(|c| *c).await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// The class of an action error.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ActionErrorCode {
    /// The parameters are wrong.
    Invalid,
    /// The service refused the credential.
    Unauthorized,
    /// The thing is not there.
    NotFound,
    /// The service asked to slow down.
    RateLimited,
    /// The service failed.
    Upstream,
    /// The network failed.
    Network,
    /// A policy refused (a short secret, a refused address).
    Policy,
    /// The printer side failed.
    Printer,
    /// Ran out of time.
    Timeout,
    /// An internal error.
    Internal,
}

/// A failed attempt. `message` is a fixed sentence (`&'static str`), so a value cannot be
/// put in it by construction.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ActionError {
    /// The class.
    pub code: ActionErrorCode,
    /// Whether the engine may retry. A transient failure sets it.
    pub retryable: bool,
    /// The wait the service asked for.
    pub retry_after: Option<Duration>,
    /// A fixed sentence.
    pub message: &'static str,
}

impl ActionError {
    /// A failure the engine must not retry.
    #[must_use]
    pub const fn permanent(code: ActionErrorCode, message: &'static str) -> Self {
        Self {
            code,
            retryable: false,
            retry_after: None,
            message,
        }
    }

    /// A failure the engine may retry.
    #[must_use]
    pub const fn transient(code: ActionErrorCode, message: &'static str) -> Self {
        Self {
            code,
            retryable: true,
            retry_after: None,
            message,
        }
    }
}

impl fmt::Display for ActionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message)
    }
}

impl std::error::Error for ActionError {}

/// What a finished action returns.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct ActionOutput {
    /// The output value (at most 256 KiB; larger fails the run `OutputTooLarge`).
    pub value: Value,
    /// Labels the action started, for the print caps.
    pub prints: u32,
    /// Batches it created.
    pub batches: Vec<BatchRef>,
}

impl ActionOutput {
    /// An output with no prints.
    #[must_use]
    pub fn new(value: Value) -> Self {
        Self {
            value,
            prints: 0,
            batches: Vec::new(),
        }
    }
}

/// A problem found in a step's parameters. `code` is a stable `param_*` string and
/// `pointer` points into the parameters; neither holds a value.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ParamIssue {
    /// The stable code.
    pub code: &'static str,
    /// A JSON Pointer below the parameters.
    pub pointer: String,
}

impl ParamIssue {
    /// An issue.
    #[must_use]
    pub fn new(code: &'static str, pointer: &str) -> Self {
        Self {
            code,
            pointer: pointer.to_owned(),
        }
    }
}

/// The defaults of an action kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ActionDefaults {
    /// Attempts (1 to 5).
    pub max_attempts: u8,
    /// Timeout of one attempt, in milliseconds.
    pub timeout_ms: u32,
    /// Whether repeating it is safe. False unless the executor says so.
    pub idempotent: bool,
}

impl Default for ActionDefaults {
    fn default() -> Self {
        Self {
            max_attempts: 1,
            timeout_ms: 30_000,
            idempotent: false,
        }
    }
}

/// What an executor sees of its step. Read-only. `Debug` prints ids only.
#[non_exhaustive]
pub struct StepContext {
    /// The run.
    pub run: RunId,
    /// The flow.
    pub flow: FlowId,
    /// The step.
    pub step: StepId,
    /// The attempt number, from 1.
    pub attempt: u8,
    /// The idempotency key for outbound requests.
    pub key: IdemKey,
    /// The batch key for print steps.
    pub batch_key: BatchKey,
    /// When the attempt must be over.
    pub deadline: Timestamp,
    /// Cancellation.
    pub cancel: CancelToken,
    /// The secret store; an executor reads only the secrets of its step's connection.
    pub secrets: Arc<dyn SecretStore>,
    /// Live or dry.
    pub mode: RunMode,
    /// The current item and its index, in a step over rows.
    pub item: Option<(u16, Value)>,
    /// True when the engine has checked every cap for this step and the flow is in the
    /// host's `auto_start_flows`: a print step may then create its batch started instead
    /// of pending.
    pub auto_start: bool,
}

impl StepContext {
    /// A context (the engine builds them; the fakes do too).
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        run: RunId,
        flow: FlowId,
        step: StepId,
        attempt: u8,
        key: IdemKey,
        batch_key: BatchKey,
        deadline: Timestamp,
        cancel: CancelToken,
        secrets: Arc<dyn SecretStore>,
        mode: RunMode,
    ) -> Self {
        Self {
            run,
            flow,
            step,
            attempt,
            key,
            batch_key,
            deadline,
            cancel,
            secrets,
            mode,
            item: None,
            auto_start: false,
        }
    }

    /// Sets `auto_start`.
    #[must_use]
    pub fn with_auto_start(mut self, yes: bool) -> Self {
        self.auto_start = yes;
        self
    }
}

impl fmt::Debug for StepContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StepContext")
            .field("run", &self.run)
            .field("flow", &self.flow)
            .field("step", &self.step)
            .field("attempt", &self.attempt)
            .field("mode", &self.mode)
            .field("has_item", &self.item.is_some())
            .finish_non_exhaustive()
    }
}

/// Runs one kind of step. `reyin-hooks` implements `http_request` and `notify`; the
/// engine's own `set_variable` and the print executors are built in.
pub trait ActionExecutor: Send + Sync {
    /// The action kind this executor handles.
    fn kind(&self) -> &'static str;

    /// Checks the parameters without running anything. Issues carry no value.
    fn validate(&self, params: &Value) -> Vec<ParamIssue>;

    /// Runs the step.
    fn execute<'a>(
        &'a self,
        cx: &'a StepContext,
        params: Value,
    ) -> BoxFuture<'a, Result<ActionOutput, ActionError>>;

    /// Runs the step as a dry run: nothing leaves the machine and nothing prints. The
    /// default refuses, so an executor that has not thought about dry runs never
    /// executes in one.
    fn dry_run<'a>(
        &'a self,
        cx: &'a StepContext,
        params: Value,
    ) -> BoxFuture<'a, Result<ActionOutput, ActionError>> {
        let _ = (cx, params);
        Box::pin(async {
            Err(ActionError::permanent(
                ActionErrorCode::Policy,
                "this action has no dry run",
            ))
        })
    }

    /// How many physical labels this action would start with the given (already resolved)
    /// parameters, asked by the engine before it executes a print step so that a cap is
    /// checked before anything is submitted. It must have no effect. `Ok(None)` means the
    /// action prints nothing; the engine refuses a print kind that answers `None` (fail
    /// closed). The default answers `Ok(None)`, so an implementor written before this
    /// method existed keeps compiling.
    ///
    /// # Errors
    ///
    /// The same [`ActionError`] rules as `execute`; an error here happened before any
    /// effect, so the engine may retry it for every kind of step.
    fn plan_prints<'a>(
        &'a self,
        params: &'a Value,
    ) -> BoxFuture<'a, Result<Option<u32>, ActionError>> {
        let _ = params;
        Box::pin(async { Ok(None) })
    }

    /// The defaults of this kind: one attempt, not idempotent unless it says so.
    fn defaults(&self) -> ActionDefaults {
        ActionDefaults::default()
    }
}
