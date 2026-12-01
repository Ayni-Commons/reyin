use std::collections::VecDeque;
use std::sync::Mutex;

use serde_json::Value;

use super::lock;
use crate::ports::{
    ActionDefaults, ActionError, ActionExecutor, ActionOutput, BoxFuture, ParamIssue, StepContext,
};

const MAX_CALLS: usize = 1000;

/// What a scripted attempt does.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum FakeOutcome {
    /// Succeeds with this value.
    Ok(Value),
    /// Fails with this error.
    Err(ActionError),
    /// Never finishes until the step is cancelled, then fails with `Cancelled`-like
    /// `Internal` error (the engine decides what a cancelled step is).
    Hang,
    /// Never answers and ignores cancellation: the engine must abandon the attempt.
    Stall,
}

/// One recorded call. `Debug` prints ids and numbers, not the parameters.
#[derive(Clone)]
#[non_exhaustive]
pub struct FakeCall {
    /// The run.
    pub run: String,
    /// The step.
    pub step: String,
    /// The attempt.
    pub attempt: u8,
    /// The idempotency key.
    pub key: String,
    /// The batch key.
    pub batch_key: String,
    /// Whether it was a dry run.
    pub dry: bool,
    /// The parameters it got.
    pub params: Value,
}

impl std::fmt::Debug for FakeCall {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeCall")
            .field("run", &self.run)
            .field("step", &self.step)
            .field("attempt", &self.attempt)
            .field("dry", &self.dry)
            .finish_non_exhaustive()
    }
}

#[derive(Default)]
struct Inner {
    script: VecDeque<FakeOutcome>,
    calls: Vec<FakeCall>,
}

/// An action executor with scripted outcomes (one per attempt; `Ok(null)` when the script
/// is empty) that records every call.
pub struct FakeAction {
    kind: &'static str,
    idempotent: bool,
    attempts: u8,
    inner: Mutex<Inner>,
}

impl std::fmt::Debug for FakeAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeAction")
            .field("kind", &self.kind)
            .field("calls", &lock(&self.inner).calls.len())
            .finish()
    }
}

impl FakeAction {
    /// A fake for an action kind.
    #[must_use]
    pub fn new(kind: &'static str) -> Self {
        Self {
            kind,
            idempotent: false,
            attempts: 1,
            inner: Mutex::new(Inner::default()),
        }
    }

    /// Says whether the kind counts as idempotent in its defaults.
    #[must_use]
    pub fn idempotent(mut self, yes: bool) -> Self {
        self.idempotent = yes;
        self
    }

    /// The default attempt count this kind reports (`ActionDefaults::max_attempts`).
    #[must_use]
    pub fn attempts(mut self, n: u8) -> Self {
        self.attempts = n;
        self
    }

    /// Queues the outcome of the next attempt.
    pub fn push(&self, o: FakeOutcome) {
        lock(&self.inner).script.push_back(o);
    }

    /// The calls so far (at most 1000).
    #[must_use]
    pub fn calls(&self) -> Vec<FakeCall> {
        lock(&self.inner).calls.clone()
    }

    async fn run(
        &self,
        cx: &StepContext,
        params: Value,
        dry: bool,
    ) -> Result<ActionOutput, ActionError> {
        let outcome = {
            let mut g = lock(&self.inner);
            if g.calls.len() < MAX_CALLS {
                g.calls.push(FakeCall {
                    run: cx.run.as_str().to_owned(),
                    step: cx.step.as_str().to_owned(),
                    attempt: cx.attempt,
                    key: cx.key.as_str().to_owned(),
                    batch_key: cx.batch_key.as_str().to_owned(),
                    dry,
                    params,
                });
            }
            g.script.pop_front().unwrap_or(FakeOutcome::Ok(Value::Null))
        };
        match outcome {
            FakeOutcome::Ok(v) => Ok(ActionOutput::new(v)),
            FakeOutcome::Err(e) => Err(e),
            FakeOutcome::Stall => std::future::pending().await,
            FakeOutcome::Hang => {
                cx.cancel.cancelled().await;
                Err(ActionError::permanent(
                    crate::ports::ActionErrorCode::Internal,
                    "cancelled while waiting",
                ))
            }
        }
    }
}

impl ActionExecutor for FakeAction {
    fn kind(&self) -> &'static str {
        self.kind
    }

    fn validate(&self, _params: &Value) -> Vec<ParamIssue> {
        Vec::new()
    }

    fn execute<'a>(
        &'a self,
        cx: &'a StepContext,
        params: Value,
    ) -> BoxFuture<'a, Result<ActionOutput, ActionError>> {
        Box::pin(self.run(cx, params, false))
    }

    fn dry_run<'a>(
        &'a self,
        cx: &'a StepContext,
        params: Value,
    ) -> BoxFuture<'a, Result<ActionOutput, ActionError>> {
        Box::pin(self.run(cx, params, true))
    }

    fn defaults(&self) -> ActionDefaults {
        ActionDefaults {
            idempotent: self.idempotent,
            max_attempts: self.attempts,
            ..ActionDefaults::default()
        }
    }
}
