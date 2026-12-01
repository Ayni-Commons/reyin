//! Trigger events, deliveries and the traits that connect trigger sources to the engine.

use std::fmt;
use std::sync::Arc;

use serde_json::Value;

use super::{BoxFuture, RunId, Timestamp, is_key};
use crate::error::{FlowError, IssueCode};
use crate::ids::{Alias, FlowId};
use crate::limits;
use crate::model::TriggerSpec;

/// What kind of trigger produced an event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum TriggerKind {
    /// A person or the control API.
    Manual,
    /// A verified inbound delivery.
    Webhook,
    /// A poll of a connection.
    Poll,
    /// A clock tick.
    Schedule,
}

impl TriggerKind {
    /// The `kind` string of a flow file.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Webhook => "webhook",
            Self::Poll => "poll",
            Self::Schedule => "schedule",
        }
    }

    /// The kind of a trigger declaration.
    #[must_use]
    pub fn of(spec: &TriggerSpec) -> Self {
        match spec {
            TriggerSpec::Webhook { .. } => Self::Webhook,
            TriggerSpec::Poll { .. } => Self::Poll,
            TriggerSpec::Schedule { .. } => Self::Schedule,
            _ => Self::Manual,
        }
    }
}

/// Where an event came from.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum EventSource {
    /// A manual run.
    Manual,
    /// The schedule.
    Schedule,
    /// A connection, by alias.
    Connection(Alias),
}

/// The version of the object an event reports (from the flow's `version_key`), as a
/// non-negative integer. A host that reads a timestamp or a revision counter may turn it
/// into an integer that grows with the object and set it on the event; an event whose
/// version it cannot read carries none. When the host sets none, the engine reads the
/// payload at `version_key` itself: an integer as it is, or a strict RFC 3339 string as UTC
/// epoch seconds (see [`crate::parse_rfc3339_secs`]). Seconds are the unit, so a webhook and a
/// poll compare like with like.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EventVersion(pub u64);

/// Why an event does not fit the limits. Fixed sentences.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum EventError {
    /// The payload is larger or nested deeper than the limits.
    #[error("event payload exceeds the limits")]
    PayloadTooLarge,
    /// A key or topic is empty, too long or holds a control character.
    #[error("event key or topic is invalid")]
    BadKey,
}

/// One occurrence offered to the engine.
///
/// `Debug` prints sizes and flags only: a payload and a business key are buyer data.
/// The fields are public so a host can read them; build one with [`TriggerEvent::new`]
/// and check it with [`TriggerEvent::check`] (a store or the engine does the same).
#[derive(Clone, PartialEq)]
#[non_exhaustive]
pub struct TriggerEvent {
    /// Where it came from.
    pub source: EventSource,
    /// The kind of trigger.
    pub kind: TriggerKind,
    /// The topic (a webhook topic or poll resource).
    pub topic: Option<String>,
    /// The payload (at most [`limits::MAX_EVENT_PAYLOAD_BYTES`]).
    pub payload: Value,
    /// When the host received it.
    pub received_at: Timestamp,
    /// `id:<delivery id>` when the signed content covers the id, otherwise
    /// `digest:<sha256 of the verified body>`; built by the host that verified it.
    pub dedupe_key: Option<String>,
    /// The business key read from the payload (for example an order number).
    pub business_key: Option<String>,
    /// The version read from the payload.
    pub version: Option<EventVersion>,
    /// True when the values come from outside (every webhook and poll event). It starts
    /// true and the engine passes it on to the print request.
    pub untrusted_values: bool,
}

impl TriggerEvent {
    /// A new event with no keys; `untrusted_values` is true.
    #[must_use]
    pub fn new(
        source: EventSource,
        kind: TriggerKind,
        payload: Value,
        received_at: Timestamp,
    ) -> Self {
        Self {
            source,
            kind,
            topic: None,
            payload,
            received_at,
            dedupe_key: None,
            business_key: None,
            version: None,
            untrusted_values: true,
        }
    }

    /// Sets the topic.
    #[must_use]
    pub fn with_topic(mut self, topic: &str) -> Self {
        self.topic = Some(topic.to_owned());
        self
    }

    /// Sets the dedupe key.
    #[must_use]
    pub fn with_dedupe_key(mut self, key: &str) -> Self {
        self.dedupe_key = Some(key.to_owned());
        self
    }

    /// Sets the business key and the version.
    #[must_use]
    pub fn with_business_key(mut self, key: &str, version: Option<EventVersion>) -> Self {
        self.business_key = Some(key.to_owned());
        self.version = version;
        self
    }

    /// Checks the sizes. Run it before the event is stored or queued.
    ///
    /// # Errors
    ///
    /// [`EventError`].
    pub fn check(&self) -> Result<(), EventError> {
        let keys_ok = self.topic.as_deref().is_none_or(is_key)
            && self.dedupe_key.as_deref().is_none_or(is_key)
            && self.business_key.as_deref().is_none_or(is_key);
        if !keys_ok {
            return Err(EventError::BadKey);
        }
        if !payload_fits(&self.payload, limits::MAX_EVENT_PAYLOAD_BYTES) {
            return Err(EventError::PayloadTooLarge);
        }
        Ok(())
    }
}

impl fmt::Debug for TriggerEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TriggerEvent")
            .field("source", &self.source)
            .field("kind", &self.kind)
            .field("topic_len", &self.topic.as_ref().map(String::len))
            .field("payload", &"<redacted>")
            .field("received_at", &self.received_at)
            .field("dedupe_key_len", &self.dedupe_key.as_ref().map(String::len))
            .field(
                "business_key_len",
                &self.business_key.as_ref().map(String::len),
            )
            .field("has_version", &self.version.is_some())
            .field("untrusted_values", &self.untrusted_values)
            .finish()
    }
}

/// Whether `v` fits in `budget` bytes and in [`limits::MAX_DEPTH`] levels, by an
/// estimate that never allocates and stops as soon as the budget is spent (so a huge
/// value costs only the budget to refuse). The estimate counts each string and key by its
/// length plus 4, each number as 20 and each other scalar as 5. It is an estimate, not
/// the exact text size.
#[must_use]
pub fn payload_fits(v: &Value, budget: usize) -> bool {
    payload_cost(v, budget).is_some()
}

/// The estimate of [`payload_fits`] as a number: `Some(cost)` when the value fits in
/// `budget`, `None` otherwise.
#[must_use]
pub fn payload_cost(v: &Value, budget: usize) -> Option<usize> {
    fn take(left: &mut usize, n: usize) -> bool {
        if n > *left {
            false
        } else {
            *left -= n;
            true
        }
    }
    fn walk(v: &Value, depth: usize, left: &mut usize) -> bool {
        match v {
            Value::Null | Value::Bool(_) => take(left, 5),
            Value::Number(_) => take(left, 20),
            Value::String(s) => take(left, s.len().saturating_add(4)),
            Value::Array(a) => {
                depth < limits::MAX_DEPTH
                    && take(left, 4)
                    && a.iter().all(|x| walk(x, depth + 1, left))
            }
            Value::Object(m) => {
                depth < limits::MAX_DEPTH
                    && take(left, 4)
                    && m.iter().all(|(k, x)| {
                        take(left, k.len().saturating_add(4)) && walk(x, depth + 1, left)
                    })
            }
        }
    }
    let mut left = budget;
    walk(v, 0, &mut left).then(|| budget - left)
}

/// What became of one event for one flow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DeliveryOutcome {
    /// A run was created.
    Accepted,
    /// The dedupe key was already claimed.
    Duplicate,
    /// The business key exists with an equal or newer version.
    Stale,
    /// The flow is disabled.
    Disabled,
    /// The event or flow was refused, with the stable code.
    Rejected(IssueCode),
    /// The engine queue is full; the host keeps the delivery `pending` and tries again.
    /// Never an HTTP reply.
    Busy,
    /// The engine is paused (`pause_all`). Nothing was claimed: the host keeps the
    /// delivery `pending` and offers it again after the resume.
    Paused,
    /// The connection is quarantined. The host records the delivery as `quarantined`;
    /// nothing was claimed and nothing prints.
    Quarantined,
}

/// The record of one event offered to one flow.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Delivery {
    /// The flow.
    pub flow: FlowId,
    /// The flow revision that matched.
    pub revision: u32,
    /// The dedupe key of the event.
    pub dedupe_key: Option<String>,
    /// The outcome.
    pub outcome: DeliveryOutcome,
    /// The run, when one was created or already existed.
    pub run: Option<RunId>,
    /// When.
    pub at: Timestamp,
}

impl Delivery {
    /// A delivery record without a run or a dedupe key.
    #[must_use]
    pub fn new(flow: FlowId, revision: u32, outcome: DeliveryOutcome, at: Timestamp) -> Self {
        Self {
            flow,
            revision,
            dedupe_key: None,
            outcome,
            run: None,
            at,
        }
    }
}

/// Where trigger sources deliver events. The engine implements it.
pub trait TriggerSink: Send + Sync {
    /// Offers an event; returns one [`Delivery`] per matching flow. Returns before any
    /// step runs. A full queue gives `FlowError::Busy`, which the host must treat as
    /// "keep pending, try again".
    fn deliver<'a>(
        &'a self,
        event: TriggerEvent,
    ) -> BoxFuture<'a, Result<Vec<Delivery>, FlowError>>;
}

/// A running subscription; dropping it unsubscribes.
pub struct Subscription {
    _guard: Box<dyn Send + Sync>,
}

impl Subscription {
    /// Wraps a guard whose `Drop` stops the source.
    #[must_use]
    pub fn new(guard: impl Send + Sync + 'static) -> Self {
        Self {
            _guard: Box::new(guard),
        }
    }
}

impl fmt::Debug for Subscription {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Subscription")
    }
}

/// A source of trigger events (a webhook listener, a poller, a clock).
pub trait TriggerSource: Send + Sync {
    /// The kind of event this source makes.
    fn kind(&self) -> TriggerKind;
    /// Starts delivering events for `spec` to `sink` until the subscription is dropped.
    fn subscribe<'a>(
        &'a self,
        spec: &'a TriggerSpec,
        sink: Arc<dyn TriggerSink>,
    ) -> BoxFuture<'a, Result<Subscription, FlowError>>;
}
