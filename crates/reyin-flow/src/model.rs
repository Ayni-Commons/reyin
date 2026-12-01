//! The flow definition model (`FlowDef` and friends).
//!
//! The model keeps what the author wrote: every optional member stays optional and no
//! default is filled in, so the canonical bytes and the hash describe the file and not
//! the engine's defaults. The engine reads the defaults through the accessors.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::ids::{Alias, ConnectionKind, FlowId, StepId, VarName};
use crate::path::Path;

/// A flow definition (format version 1).
#[derive(Clone, Debug, PartialEq)]
pub struct FlowDef {
    /// Flow id.
    pub id: FlowId,
    /// Display name.
    pub name: String,
    /// Free description.
    pub description: Option<String>,
    /// The author's edit counter.
    pub revision: u32,
    /// What the flow needs from the host.
    pub requires: Option<Requires>,
    /// What starts the flow.
    pub trigger: TriggerSpec,
    /// Declared variables.
    pub vars: Option<Vec<VarDecl>>,
    /// The steps, in order.
    pub steps: Vec<StepDef>,
    /// Caps the file may lower.
    pub limits: Option<FlowLimits>,
    /// What history keeps and redacts.
    pub history: Option<HistoryPolicy>,
    /// Notes (keys start with `x-`); not part of the canonical form or the hash.
    pub meta: Option<Meta>,
}

/// `requires`: aliases the flow uses. Hosts bind them to real connections, printers and
/// templates on import; the file never names a host, a printer id or a path.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Requires {
    /// Connections (alias and kind).
    pub connections: Option<Vec<ConnectionRef>>,
    /// Printer aliases.
    pub printers: Option<Vec<Alias>>,
    /// Template aliases.
    pub templates: Option<Vec<Alias>>,
}

/// A connection the flow needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectionRef {
    /// Alias used inside the file.
    pub alias: Alias,
    /// Open kind such as `shopify`; the host decides which kinds exist.
    pub kind: ConnectionKind,
}

/// What starts a flow.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TriggerSpec {
    /// Started by a person or the control API.
    Manual {
        /// Declared inputs.
        inputs: Option<Vec<VarDecl>>,
    },
    /// A verified inbound delivery for `(connection, topic)`.
    Webhook {
        /// Connection alias.
        connection: Alias,
        /// Topic.
        topic: String,
        /// Business key path (below `trigger.payload`).
        business_key: Option<Path>,
        /// Monotonic version path (below `trigger.payload`).
        version_key: Option<Path>,
        /// Reconcile poll interval, in seconds.
        reconcile_secs: Option<u32>,
    },
    /// A poll of a connection's resource.
    Poll {
        /// Connection alias.
        connection: Alias,
        /// Resource.
        resource: String,
        /// Interval, in seconds.
        every_secs: u32,
        /// Business key path (below `trigger.payload`).
        business_key: Option<Path>,
        /// Monotonic version path (below `trigger.payload`).
        version_key: Option<Path>,
    },
    /// A fixed interval (cron is deferred).
    Schedule {
        /// Interval, in seconds.
        every_secs: u32,
    },
}

impl TriggerSpec {
    /// The `kind` string of the trigger.
    #[must_use]
    pub const fn kind_str(&self) -> &'static str {
        match self {
            Self::Manual { .. } => "manual",
            Self::Webhook { .. } => "webhook",
            Self::Poll { .. } => "poll",
            Self::Schedule { .. } => "schedule",
        }
    }
}

/// A scalar value: a variable default or a condition operand.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Scalar {
    /// JSON null (variable defaults only).
    Null,
    /// A boolean.
    Bool(bool),
    /// An integer (no floats exist in a flow file).
    Int(i64),
    /// A string.
    Str(String),
}

/// A variable declaration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VarDecl {
    /// Name.
    pub name: VarName,
    /// Default, if the author wrote one.
    pub default: Option<Scalar>,
}

/// The kind of a step.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum ActionKind {
    /// Print one label.
    PrintLabel,
    /// Print a batch from rows.
    RunBatch,
    /// Call a connection over HTTP.
    HttpRequest,
    /// Set a variable.
    SetVariable,
    /// Notify.
    Notify,
}

impl ActionKind {
    /// The `kind` string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PrintLabel => "print_label",
            Self::RunBatch => "run_batch",
            Self::HttpRequest => "http_request",
            Self::SetVariable => "set_variable",
            Self::Notify => "notify",
        }
    }

    pub(crate) fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "print_label" => Self::PrintLabel,
            "run_batch" => Self::RunBatch,
            "http_request" => Self::HttpRequest,
            "set_variable" => Self::SetVariable,
            "notify" => Self::Notify,
            _ => return None,
        })
    }

    /// Whether the step prints labels.
    #[must_use]
    pub const fn prints(self) -> bool {
        matches!(self, Self::PrintLabel | Self::RunBatch)
    }
}

/// The action of a step: its kind and its parameters.
#[derive(Clone, Debug, PartialEq)]
pub struct ActionSpec {
    /// Kind.
    pub kind: ActionKind,
    /// Parameters, shaped per kind (checked by [`crate::validate`]).
    pub params: Value,
}

/// What to do when a step fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum OnError {
    /// Stop the run (default).
    Stop,
    /// Record the failure and go on.
    Continue,
    /// As `Continue`, recorded as skipped.
    Skip,
}

impl OnError {
    /// The string in the file.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stop => "stop",
            Self::Continue => "continue",
            Self::Skip => "skip",
        }
    }
}

/// Retry jitter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Jitter {
    /// No jitter.
    None,
    /// Full jitter.
    Full,
}

impl Jitter {
    /// The string in the file.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Full => "full",
        }
    }
}

/// The retry members the author wrote; the engine fills the rest from the kind's
/// defaults.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RetrySpec {
    /// Attempts, 1 to 5.
    pub max_attempts: Option<u8>,
    /// First delay in milliseconds.
    pub initial_ms: Option<u32>,
    /// Growth factor in percent.
    pub factor_percent: Option<u16>,
    /// Longest delay in milliseconds.
    pub max_ms: Option<u32>,
    /// Jitter.
    pub jitter: Option<Jitter>,
}

/// A comparison operator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CmpOp {
    /// Equal.
    Eq,
    /// Not equal.
    Ne,
    /// Greater than.
    Gt,
    /// Greater or equal.
    Ge,
    /// Less than.
    Lt,
    /// Less or equal.
    Le,
    /// Member of a list.
    In,
    /// Contains.
    Contains,
    /// Starts with.
    StartsWith,
    /// Ends with.
    EndsWith,
}

impl CmpOp {
    /// The string in the file.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Eq => "eq",
            Self::Ne => "ne",
            Self::Gt => "gt",
            Self::Ge => "ge",
            Self::Lt => "lt",
            Self::Le => "le",
            Self::In => "in",
            Self::Contains => "contains",
            Self::StartsWith => "starts_with",
            Self::EndsWith => "ends_with",
        }
    }

    pub(crate) fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "eq" => Self::Eq,
            "ne" => Self::Ne,
            "gt" => Self::Gt,
            "ge" => Self::Ge,
            "lt" => Self::Lt,
            "le" => Self::Le,
            "in" => Self::In,
            "contains" => Self::Contains,
            "starts_with" => Self::StartsWith,
            "ends_with" => Self::EndsWith,
            _ => return None,
        })
    }
}

/// The right-hand side of a comparison.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Operand {
    /// One scalar (string, integer or boolean).
    One(Scalar),
    /// A list, for `in`.
    List(Vec<Scalar>),
}

/// A bounded predicate. There is no expression language: no regular expression and no
/// evaluation of text.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Condition {
    /// All hold.
    All(Vec<Condition>),
    /// Any holds.
    Any(Vec<Condition>),
    /// Negation.
    Not(Box<Condition>),
    /// The path exists.
    Exists(Path),
    /// A comparison.
    Cmp {
        /// Operator.
        op: CmpOp,
        /// Left side.
        path: Path,
        /// Right side.
        value: Operand,
    },
}

/// One step.
#[derive(Clone, Debug, PartialEq)]
pub struct StepDef {
    /// Id, unique in the flow.
    pub id: StepId,
    /// Display name.
    pub name: Option<String>,
    /// Guard.
    pub when: Option<Condition>,
    /// What the step does.
    pub action: ActionSpec,
    /// Retry members written by the author.
    pub retry: Option<RetrySpec>,
    /// Timeout in milliseconds.
    pub timeout_ms: Option<u32>,
    /// Idempotency override.
    pub idempotent: Option<bool>,
    /// Failure policy.
    pub on_error: Option<OnError>,
}

/// `limits`: caps the file may lower; the host owns the ceilings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FlowLimits {
    /// Labels per run.
    pub max_prints_per_run: Option<u32>,
    /// Labels per day.
    pub max_prints_per_day: Option<u32>,
    /// Run timeout in seconds.
    pub run_timeout_secs: Option<u32>,
    /// Concurrent runs.
    pub max_runs_in_flight: Option<u8>,
}

/// `history`: what a run record keeps and redacts (paths below `trigger.payload`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HistoryPolicy {
    /// Paths kept.
    pub keep: Option<Vec<Path>>,
    /// Paths redacted.
    pub redact: Option<Vec<Path>>,
}

/// `meta`: notes the engine ignores.
pub type Meta = BTreeMap<String, String>;
