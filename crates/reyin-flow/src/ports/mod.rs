//! Host traits: what the flow engine needs from its host, and the plain data types that
//! cross those traits (spec section 3.3).
//!
//! # Rules every trait here follows
//!
//! * **Extension traits only grow with default bodies.** A method added after the first
//!   release must have a default body, so an implementor in another crate keeps
//!   compiling (`tests/external_implementor.rs` guards this). A default body fails
//!   closed: it returns an `Unsupported`-style error and never does the work unchecked.
//! * **No value in an error.** Errors are enums of fixed sentences. They never carry a
//!   secret, a payload value, a record or a template value, and the `Debug` output of the
//!   data types here prints counts and ids instead of values.
//! * **Transient is not terminal.** Every error type has an `is_transient` method. A
//!   caller must retry a transient error later and must not turn it into a final
//!   failure of a run, a batch or a delivery.
//! * **Limits before allocation.** Every constructor and every store call checks sizes
//!   (see [`crate::limits`]) before it copies or stores a value.
//! * **Secrets are never stored or serialised.** [`SecretValue`] has no `Serialize`,
//!   `Clone` or `Display`; its `Debug` output is `<redacted>`.
//!
//! No engine, no network and no database are in this module. A SQLite implementation of
//! [`RunStore`] and [`FlowStore`] lives in the facade crate and must pass the same
//! conformance tests as the in-memory stores of the `testing` feature.

mod action;
mod error;
mod event;
mod flow_store;
mod print;
pub(crate) mod run;
mod secret;
mod time;

use std::future::Future;
use std::pin::Pin;

pub use action::{
    ActionDefaults, ActionError, ActionErrorCode, ActionExecutor, ActionOutput, CancelSource,
    CancelToken, ParamIssue, StepContext,
};
pub use error::StoreError;
pub use event::{
    Delivery, DeliveryOutcome, EventError, EventSource, EventVersion, Subscription, TriggerEvent,
    TriggerKind, TriggerSink, TriggerSource, payload_cost, payload_fits,
};
pub use flow_store::{AuditEvent, AuditFilter, AuditKind, AuditLog, FlowStore, StoredFlow};
pub use print::{
    BatchRef, BatchState, PrintError, PrintPlan, PrintPort, PrintReceipt, PrintRequest, PrintStatus,
};
pub use run::{
    Actor, AttemptInfo, AttemptOutcome, BatchKey, ClaimOutcome, FailureCode, IdemKey, Label,
    LedgerWindow, NewRun, PruneCutoffs, PruneReport, RunContext, RunFailure, RunFilter, RunId,
    RunInfo, RunMode, RunState, RunStore, SkipReason, StepInfo, StepState,
};
pub use secret::{SecretError, SecretRef, SecretStore, SecretValue};
pub use time::{Clock, Rng, SystemClock, SystemRng, Timestamp};

/// A boxed future, so every trait here can be used as `dyn` without another dependency.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A short label: `[a-z0-9][a-z0-9_.-]{0,max-1}`.
pub(crate) fn is_label(s: &str, max: usize) -> bool {
    let b = s.as_bytes();
    !b.is_empty()
        && b.len() <= max
        && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
        && b.iter().all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'.' | b'-')
        })
}

/// A key of an event: 1 to [`crate::limits::MAX_EVENT_KEY_BYTES`] bytes, no control
/// character.
pub(crate) fn is_key(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= crate::limits::MAX_EVENT_KEY_BYTES
        && !s.chars().any(char::is_control)
}
