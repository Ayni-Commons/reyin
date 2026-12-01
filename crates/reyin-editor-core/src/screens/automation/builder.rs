//! The flow builder's draft: what a person edits in the three blocks (when, only when,
//! then), and its round trip to the flow document of the file format (F3).
//!
//! * [`FlowDraft::from_document`] reads a document the daemon holds; [`FlowDraft::to_document`]
//!   writes it back. **An untouched document round-trips unchanged** (test
//!   `untouched_document_round_trips_unchanged`), and **what the builder cannot edit is kept
//!   as it is**: a step of another kind (`set_variable`, `notify`), a step with a shape this
//!   version does not model, a check it has no operator for, the members `vars`, `history`, `meta`
//!   and any member it does not know. A save never drops a field (test
//!   `unknown_and_read_only_steps_survive_a_save`). A document with a start or a step kind it does
//!   not know cannot be edited at all: it opens read-only with one sentence ([`ReadOnlyReason`]).
//! * [`FlowDraft::for_save`] is the document that is validated and put: the same document with
//!   the next revision number.
//! * [`FlowDraft::apply`] is the one way the screen changes a draft ([`Edit`]). It refuses what
//!   the file format never allows and says why ([`Refusal`]); a header or query value that looks
//!   like a credential is refused and cleared, never kept in state.
//! * The draft's text fields are `String`s because they must come back byte for byte; every
//!   screen draws them through [`display_text`].
//!
//! The "Only when" block is the same condition on every step (the file format has conditions per
//! step only). A document whose steps have different conditions opens with the block read-only
//! and each step's condition kept ([`FlowDraft::per_step_conditions`]).

use super::builder_api::Choices;
use super::builder_checks::{
    CheckLimit, CheckNode, Checks, LeafOp, NameRule, Num, Operand, ValueKind, add_check, full_path,
    name_rule, remove_check, set_leaf_op,
};
use crate::screens::text::{DisplayText, display_text};
use serde_json::{Map, Value};
use std::collections::BTreeSet;

/// The most steps a flow has (`reyin_flow::limits::STEPS`).
pub const MAX_STEPS: usize = 50;
/// The most rows of one list of a step (label fields, headers, query values).
pub const MAX_ROWS: usize = 64;
/// The largest flow document, in bytes (`reyin_flow::limits::MAX_FILE_BYTES`; CA-07).
pub const FLOW_DOC_MAX_BYTES: usize = 32 * 1024;
/// `schedule.every_secs`.
pub const SCHEDULE_EVERY_SECS: std::ops::RangeInclusive<i64> = 60..=604_800;
/// `poll.every_secs`.
pub const POLL_EVERY_SECS: std::ops::RangeInclusive<i64> = 60..=86_400;
/// `reconcile_secs`.
pub const RECONCILE_SECS: std::ops::RangeInclusive<i64> = 300..=86_400;
/// `print_label.copies`.
pub const COPIES: std::ops::RangeInclusive<i64> = 1..=100;
/// `run_batch.chunk`.
pub const CHUNK: std::ops::RangeInclusive<i64> = 1..=1000;
/// A step's timeout in seconds (`timeout_ms` 1000 to 120000).
pub const TIMEOUT_SECS: std::ops::RangeInclusive<i64> = 1..=120;
/// `retry.max_attempts`.
pub const TRIES: std::ops::RangeInclusive<i64> = 1..=5;
/// `limits.max_prints_per_run`.
pub const PRINTS_PER_RUN: std::ops::RangeInclusive<i64> = 1..=100;
/// `limits.max_prints_per_day`.
pub const PRINTS_PER_DAY: std::ops::RangeInclusive<i64> = 1..=300;
/// The longest flow name, in characters.
pub const NAME_CHARS: usize = 120;
/// The longest description, in characters.
pub const DESCRIPTION_CHARS: usize = 1000;

/// Why a document cannot be edited here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadOnlyReason {
    /// The flow starts in a way this version does not know.
    UnknownTrigger,
    /// A step has a kind this version does not know.
    UnknownStepKind,
    /// The document is not in a shape this version understands.
    NotUnderstood,
    /// The background service is not reachable: the last document stays readable.
    ServiceOffline,
}

impl ReadOnlyReason {
    /// The one sentence shown.
    #[must_use]
    pub const fn sentence(self) -> &'static str {
        match self {
            Self::UnknownTrigger => {
                "This flow starts in a way this version of Reyin cannot edit, so it is shown read-only."
            }
            Self::UnknownStepKind => {
                "This flow has a step this version of Reyin cannot edit, so it is shown read-only."
            }
            Self::NotUnderstood => {
                "This flow is not written in a form this version of Reyin understands, so it is shown read-only."
            }
            Self::ServiceOffline => {
                "The automation service is not running. You can read this flow but not change it."
            }
        }
    }
}

/// Which revisions of a flow the daemon held when the draft was read: the stored (approved or not)
/// one, and a revision held for approval.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Basis {
    /// The stored revision.
    pub stored: Option<u32>,
    /// The revision waiting for approval.
    pub held: Option<u32>,
}

// ---- the start -----------------------------------------------------------------------------------

/// What can start a flow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TriggerKind {
    /// "I press Run".
    Manual,
    /// "A shop sends an event".
    Webhook,
    /// "Check a shop on a schedule".
    Poll,
    /// "Every N minutes".
    Schedule,
}

impl TriggerKind {
    /// The kinds, in the order the picker lists them.
    pub const ALL: [Self; 4] = [Self::Manual, Self::Webhook, Self::Poll, Self::Schedule];

    /// The name of the choice.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Manual => "I press Run",
            Self::Webhook => "A shop sends an event",
            Self::Poll => "Check a shop on a schedule",
            Self::Schedule => "Every N minutes",
        }
    }

    /// One line about the choice.
    #[must_use]
    pub const fn hint(self) -> &'static str {
        match self {
            Self::Manual => "Manual. Good for trying a flow out.",
            Self::Webhook => "For example, an order is paid. Needs a connection and the listener.",
            Self::Poll => "Ask the shop for changes every N minutes.",
            Self::Schedule => {
                "Run at a fixed interval, from 1 minute to 7 days. Daily or weekly times are not available in this version."
            }
        }
    }

    /// A fixed word for a control's value.
    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Webhook => "webhook",
            Self::Poll => "poll",
            Self::Schedule => "schedule",
        }
    }

    /// The kind a control value names.
    #[must_use]
    pub fn from_slug(slug: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.slug() == slug)
    }
}

/// The unit an interval is typed in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EveryUnit {
    /// Minutes (60 seconds).
    Minutes,
    /// Seconds (an interval that is not a whole number of minutes).
    Seconds,
}

impl EveryUnit {
    /// The word shown beside the number.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::Minutes => "minutes",
            Self::Seconds => "seconds",
        }
    }
}

/// An interval as typed, with its unit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Every {
    /// The number typed.
    pub text: Num,
    /// Its unit.
    pub unit: EveryUnit,
}

impl Every {
    /// An interval from seconds: minutes when it is a whole number of them.
    #[must_use]
    pub fn from_secs(secs: i64) -> Self {
        if secs > 0 && secs % 60 == 0 {
            Self {
                text: Num::from_int(secs / 60),
                unit: EveryUnit::Minutes,
            }
        } else {
            Self {
                text: Num::from_int(secs),
                unit: EveryUnit::Seconds,
            }
        }
    }

    /// The interval in seconds, if the text is a number.
    #[must_use]
    pub fn secs(&self) -> Option<i64> {
        let n = self.text.get()?;
        match self.unit {
            EveryUnit::Minutes => n.checked_mul(60),
            EveryUnit::Seconds => Some(n),
        }
    }
}

/// The start block.
#[derive(Clone, Debug, PartialEq)]
pub enum TriggerDraft {
    /// Started by a person. The declared inputs (if any) are kept as they are.
    Manual {
        /// The `inputs` member, kept.
        inputs: Option<Value>,
    },
    /// A shop sends an event.
    Webhook {
        /// The connection's alias.
        connection: String,
        /// The event.
        topic: String,
        /// The field that says which order it is ("Print once per order, using"), as a path.
        business_key: String,
        /// The field that says how new it is ("Ignore older versions, using"), as a path.
        version_key: String,
        /// Seconds between catch-up checks, if set.
        reconcile: Num,
    },
    /// Ask the shop on a schedule.
    Poll {
        /// The connection's alias.
        connection: String,
        /// The resource asked for.
        resource: String,
        /// The interval.
        every: Every,
        /// The order field, as a path.
        business_key: String,
        /// The version field, as a path.
        version_key: String,
    },
    /// Run at a fixed interval.
    Schedule {
        /// The interval.
        every: Every,
    },
}

impl TriggerDraft {
    /// Which kind the start is.
    #[must_use]
    pub const fn kind(&self) -> TriggerKind {
        match self {
            Self::Manual { .. } => TriggerKind::Manual,
            Self::Webhook { .. } => TriggerKind::Webhook,
            Self::Poll { .. } => TriggerKind::Poll,
            Self::Schedule { .. } => TriggerKind::Schedule,
        }
    }

    /// A new, empty start of `kind`.
    #[must_use]
    pub fn new(kind: TriggerKind) -> Self {
        match kind {
            TriggerKind::Manual => Self::Manual { inputs: None },
            TriggerKind::Webhook => Self::Webhook {
                connection: String::new(),
                topic: String::new(),
                business_key: String::new(),
                version_key: String::new(),
                reconcile: Num::unset(),
            },
            TriggerKind::Poll => Self::Poll {
                connection: String::new(),
                resource: String::new(),
                every: Every::from_secs(900),
                business_key: String::new(),
                version_key: String::new(),
            },
            TriggerKind::Schedule => Self::Schedule {
                every: Every::from_secs(900),
            },
        }
    }

    /// The connection alias the start uses, if any.
    #[must_use]
    pub fn connection(&self) -> Option<&str> {
        match self {
            Self::Webhook { connection, .. } | Self::Poll { connection, .. } => Some(connection),
            _ => None,
        }
    }

    /// Whether the start needs to say which order an event is (a shop start).
    #[must_use]
    pub const fn needs_business_key(&self) -> bool {
        matches!(self, Self::Webhook { .. } | Self::Poll { .. })
    }

    /// What the start says, in words, for the comparison of two versions.
    #[must_use]
    pub fn facts(&self) -> Vec<(String, String)> {
        let mut out = vec![("kind".to_owned(), self.kind().label().to_owned())];
        match self {
            Self::Manual { .. } => {}
            Self::Webhook {
                connection,
                topic,
                business_key,
                version_key,
                reconcile,
            } => {
                out.push(("connection".into(), connection.clone()));
                out.push(("event".into(), topic.clone()));
                out.push(("order field".into(), business_key.clone()));
                out.push(("version field".into(), version_key.clone()));
                out.push(("catch-up seconds".into(), reconcile.text().to_owned()));
            }
            Self::Poll {
                connection,
                resource,
                every,
                business_key,
                version_key,
            } => {
                out.push(("connection".into(), connection.clone()));
                out.push(("resource".into(), resource.clone()));
                out.push((
                    "interval".into(),
                    format!("{} {}", every.text.text(), every.unit.word()),
                ));
                out.push(("order field".into(), business_key.clone()));
                out.push(("version field".into(), version_key.clone()));
            }
            Self::Schedule { every } => out.push((
                "interval".into(),
                format!("{} {}", every.text.text(), every.unit.word()),
            )),
        }
        out
    }

    fn to_value(&self) -> Value {
        let mut m = Map::new();
        let kind = |m: &mut Map<String, Value>, k: &str| {
            m.insert("kind".to_owned(), Value::from(k));
        };
        let opt = |m: &mut Map<String, Value>, k: &str, v: &str| {
            if !v.is_empty() {
                m.insert(k.to_owned(), Value::from(v));
            }
        };
        match self {
            Self::Manual { inputs } => {
                kind(&mut m, "manual");
                if let Some(inputs) = inputs {
                    m.insert("inputs".to_owned(), inputs.clone());
                }
            }
            Self::Webhook {
                connection,
                topic,
                business_key,
                version_key,
                reconcile,
            } => {
                kind(&mut m, "webhook");
                m.insert("connection".into(), Value::from(connection.clone()));
                m.insert("topic".into(), Value::from(topic.clone()));
                opt(&mut m, "business_key", business_key);
                opt(&mut m, "version_key", version_key);
                if let Some(n) = reconcile.to_value() {
                    m.insert("reconcile_secs".into(), n);
                }
            }
            Self::Poll {
                connection,
                resource,
                every,
                business_key,
                version_key,
            } => {
                kind(&mut m, "poll");
                m.insert("connection".into(), Value::from(connection.clone()));
                m.insert("resource".into(), Value::from(resource.clone()));
                if let Some(n) = every.secs() {
                    m.insert("every_secs".into(), Value::from(n));
                }
                opt(&mut m, "business_key", business_key);
                opt(&mut m, "version_key", version_key);
            }
            Self::Schedule { every } => {
                kind(&mut m, "schedule");
                if let Some(n) = every.secs() {
                    m.insert("every_secs".into(), Value::from(n));
                }
            }
        }
        Value::Object(m)
    }

    fn parse(value: &Value) -> Option<Self> {
        let m = value.as_object()?;
        let text = |k: &str| m.get(k).map(|v| v.as_str().map(str::to_owned));
        let only = |allowed: &[&str]| m.keys().all(|k| allowed.contains(&k.as_str()));
        match m.get("kind")?.as_str()? {
            "manual" => only(&["kind", "inputs"]).then(|| Self::Manual {
                inputs: m.get("inputs").cloned(),
            }),
            "webhook" => {
                if !only(&[
                    "kind",
                    "connection",
                    "topic",
                    "business_key",
                    "version_key",
                    "reconcile_secs",
                ]) {
                    return None;
                }
                let reconcile = match m.get("reconcile_secs") {
                    None => Num::unset(),
                    Some(v) => Num::from_int(v.as_i64()?),
                };
                Some(Self::Webhook {
                    connection: text("connection")??,
                    topic: text("topic")??,
                    business_key: text("business_key").unwrap_or(Some(String::new()))?,
                    version_key: text("version_key").unwrap_or(Some(String::new()))?,
                    reconcile,
                })
            }
            "poll" => only(&[
                "kind",
                "connection",
                "resource",
                "every_secs",
                "business_key",
                "version_key",
            ])
            .then(|| {
                Some(Self::Poll {
                    connection: text("connection")??,
                    resource: text("resource")??,
                    every: Every::from_secs(m.get("every_secs")?.as_i64()?),
                    business_key: text("business_key").unwrap_or(Some(String::new()))?,
                    version_key: text("version_key").unwrap_or(Some(String::new()))?,
                })
            })?,
            "schedule" => only(&["kind", "every_secs"]).then(|| {
                Some(Self::Schedule {
                    every: Every::from_secs(m.get("every_secs")?.as_i64()?),
                })
            })?,
            _ => None,
        }
    }
}

// ---- steps ---------------------------------------------------------------------------------------

/// One line of a list of a step: a label field, a query value, a header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// The name.
    pub key: String,
    /// The value.
    pub value: Operand,
}

impl Row {
    fn text(key: &str, value: &str) -> Self {
        Self {
            key: key.to_owned(),
            value: Operand::text(value),
        }
    }
}

fn rows_to_value(rows: &[Row]) -> Value {
    let mut m = Map::new();
    for row in rows.iter().filter(|r| !r.key.is_empty()) {
        m.insert(row.key.clone(), row.value.to_value());
    }
    Value::Object(m)
}

fn rows_from_value(value: &Value, text_only: bool) -> Option<Vec<Row>> {
    let map = value.as_object()?;
    map.iter()
        .map(|(key, v)| {
            let value = Operand::from_value(v)?;
            (!text_only || value.kind == ValueKind::Text).then(|| Row {
                key: key.clone(),
                value,
            })
        })
        .collect()
}

/// A request method.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HttpMethod {
    /// `GET`.
    Get,
    /// `POST`.
    Post,
    /// `PUT`.
    Put,
    /// `PATCH`.
    Patch,
    /// `DELETE`.
    Delete,
}

impl HttpMethod {
    /// The methods a flow may use.
    pub const ALL: [Self; 5] = [Self::Get, Self::Post, Self::Put, Self::Patch, Self::Delete];

    /// The name as the file spells it.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
        }
    }

    /// The method a name spells.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.name() == name)
    }

    /// Whether the method repeats safely without a protection key (the engine's rule).
    #[must_use]
    pub const fn repeats_safely(self) -> bool {
        matches!(self, Self::Get | Self::Put | Self::Delete)
    }
}

/// A request body.
#[derive(Clone, Debug, PartialEq)]
pub enum Body {
    /// Plain text.
    Text(String),
    /// A JSON object or list.
    Json(Value),
}

impl Body {
    /// The body as typed: text that is a JSON object or list becomes one, any other text stays
    /// text.
    #[must_use]
    pub fn from_typed(text: &str) -> Option<Self> {
        if text.is_empty() {
            return None;
        }
        let trimmed = text.trim_start();
        if trimmed.starts_with(['{', '['])
            && let Ok(value) = serde_json::from_str::<Value>(text)
        {
            return Some(Self::Json(value));
        }
        Some(Self::Text(text.to_owned()))
    }

    /// The body as shown in the text box.
    #[must_use]
    pub fn typed(&self) -> String {
        match self {
            Self::Text(t) => t.clone(),
            Self::Json(v) => v.to_string(),
        }
    }

    fn to_value(&self) -> Value {
        match self {
            Self::Text(t) => Value::from(t.clone()),
            Self::Json(v) => v.clone(),
        }
    }
}

/// "Print a label".
#[derive(Clone, Debug, PartialEq)]
pub struct PrintStep {
    /// The label design's alias.
    pub template: String,
    /// The printer's alias.
    pub printer: String,
    /// The label fields: variable of the design, and what fills it.
    pub data: Vec<Row>,
    /// Copies; unset means one.
    pub copies: Num,
}

/// "Print a batch".
#[derive(Clone, Debug, PartialEq)]
pub struct BatchStep {
    /// The label design's alias.
    pub template: String,
    /// The printer's alias.
    pub printer: String,
    /// The path of the list of rows.
    pub rows: String,
    /// The label fields: variable of the design, and what fills it for each row.
    pub mapping: Vec<Row>,
    /// Labels per group; unset uses the default.
    pub chunk: Num,
}

/// "Call a web service".
#[derive(Clone, Debug, PartialEq)]
pub struct HttpStep {
    /// The connection's alias.
    pub connection: String,
    /// The method.
    pub method: HttpMethod,
    /// The address on the connection's host; starts with `/`.
    pub address: String,
    /// Query values.
    pub query: Vec<Row>,
    /// Extra headers: fixed text only.
    pub headers: Vec<Row>,
    /// The message body.
    pub body: Option<Body>,
    /// The accepted statuses, kept as they are.
    pub expect_status: Option<Value>,
    /// "Safe to repeat": the flow sends a repeat-protection key.
    pub repeat_protect: Option<bool>,
}

/// What a step does.
#[derive(Clone, Debug, PartialEq)]
pub enum StepBody {
    /// Print a label.
    Print(PrintStep),
    /// Print a batch.
    Batch(BatchStep),
    /// Call a web service.
    Http(HttpStep),
    /// A step this version cannot edit, kept whole (without its condition).
    Kept(Map<String, Value>),
}

/// What to do when a step fails.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnError {
    /// Stop the flow.
    Stop,
    /// Go on with the next step.
    Continue,
    /// Go on, and note that this step was skipped.
    Skip,
}

impl OnError {
    /// The choices.
    pub const ALL: [Self; 3] = [Self::Stop, Self::Continue, Self::Skip];

    /// The word the file spells.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Stop => "stop",
            Self::Continue => "continue",
            Self::Skip => "skip",
        }
    }

    /// The sentence shown.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Stop => "Stop the flow",
            Self::Continue => "Go on with the next step",
            Self::Skip => "Skip this step and go on",
        }
    }

    /// From the file's word.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|o| o.name() == name)
    }
}

/// One step of the flow.
#[derive(Clone, Debug, PartialEq)]
pub struct StepDraft {
    /// The step's id.
    pub id: String,
    /// Its name, if any.
    pub name: Option<String>,
    /// What it does.
    pub body: StepBody,
    /// Seconds before it gives up; unset uses the kind's default.
    pub timeout_secs: Num,
    /// Tries; unset uses the kind's default.
    pub tries: Num,
    /// What to do on failure; unset stops.
    pub on_error: Option<OnError>,
    /// The `idempotent` member, kept.
    pub idempotent: Option<bool>,
    /// The other members of `retry`, kept.
    retry_rest: Map<String, Value>,
    /// This step's own condition, when the steps have different ones.
    when_raw: Option<Value>,
}

impl StepDraft {
    fn new(id: String, body: StepBody) -> Self {
        Self {
            id,
            name: None,
            body,
            timeout_secs: Num::unset(),
            tries: Num::unset(),
            on_error: None,
            idempotent: None,
            retry_rest: Map::new(),
            when_raw: None,
        }
    }

    /// Whether the person can edit the step.
    #[must_use]
    pub const fn editable(&self) -> bool {
        !matches!(self.body, StepBody::Kept(_))
    }

    /// What the step says, in words, for the comparison of two versions.
    #[must_use]
    pub fn facts(&self) -> Vec<(String, String)> {
        let rows = |rows: &[Row]| {
            rows.iter()
                .map(|r| format!("{} = {}", r.key, r.value.text))
                .collect::<Vec<_>>()
                .join(", ")
        };
        let mut out: Vec<(String, String)> = Vec::new();
        match &self.body {
            StepBody::Print(p) => {
                out.push(("Label design".into(), p.template.clone()));
                out.push(("Printer".into(), p.printer.clone()));
                out.push(("Copies".into(), p.copies.text().to_owned()));
                out.push(("Label fields".into(), rows(&p.data)));
            }
            StepBody::Batch(b) => {
                out.push(("Label design".into(), b.template.clone()));
                out.push(("Printer".into(), b.printer.clone()));
                out.push(("Rows from".into(), b.rows.clone()));
                out.push(("Label fields".into(), rows(&b.mapping)));
                out.push(("Group size".into(), b.chunk.text().to_owned()));
            }
            StepBody::Http(h) => {
                out.push(("Connection".into(), h.connection.clone()));
                out.push(("Method".into(), h.method.name().to_owned()));
                out.push(("Address".into(), h.address.clone()));
                out.push(("Query".into(), rows(&h.query)));
                out.push(("Headers".into(), rows(&h.headers)));
                out.push((
                    "Message body".into(),
                    h.body.as_ref().map(Body::typed).unwrap_or_default(),
                ));
            }
            StepBody::Kept(m) => {
                out.push(("Kept as it is".into(), Value::Object(m.clone()).to_string()))
            }
        }
        if self.editable() {
            out.push(("Gives up after".into(), self.timeout_secs.text().to_owned()));
            out.push(("Tries".into(), self.tries.text().to_owned()));
            out.push((
                "If this step fails".into(),
                self.on_error
                    .map_or("Stop the flow", OnError::label)
                    .to_owned(),
            ));
        }
        out
    }

    fn params(&self) -> Option<Value> {
        let mut p = Map::new();
        match &self.body {
            StepBody::Print(s) => {
                p.insert("template".into(), Value::from(s.template.clone()));
                p.insert("printer".into(), Value::from(s.printer.clone()));
                p.insert("data".into(), rows_to_value(&s.data));
                if let Some(n) = s.copies.to_value() {
                    p.insert("copies".into(), n);
                }
            }
            StepBody::Batch(s) => {
                p.insert("template".into(), Value::from(s.template.clone()));
                p.insert("printer".into(), Value::from(s.printer.clone()));
                p.insert("rows".into(), Value::from(s.rows.clone()));
                p.insert("mapping".into(), rows_to_value(&s.mapping));
                if let Some(n) = s.chunk.to_value() {
                    p.insert("chunk".into(), n);
                }
            }
            StepBody::Http(s) => {
                p.insert("connection".into(), Value::from(s.connection.clone()));
                p.insert("method".into(), Value::from(s.method.name()));
                p.insert("path".into(), Value::from(s.address.clone()));
                if s.query.iter().any(|r| !r.key.is_empty()) {
                    p.insert("query".into(), rows_to_value(&s.query));
                }
                if s.headers.iter().any(|r| !r.key.is_empty()) {
                    p.insert("headers".into(), rows_to_value(&s.headers));
                }
                if let Some(body) = &s.body {
                    p.insert("body".into(), body.to_value());
                }
                if let Some(v) = &s.expect_status {
                    p.insert("expect_status".into(), v.clone());
                }
                if let Some(b) = s.repeat_protect {
                    p.insert("idempotency_key".into(), Value::from(b));
                }
            }
            StepBody::Kept(_) => return None,
        }
        Some(Value::Object(p))
    }

    fn to_value(&self, when: Option<&Value>) -> Value {
        let mut m = match &self.body {
            StepBody::Kept(raw) => raw.clone(),
            body => {
                let mut m = Map::new();
                m.insert("id".into(), Value::from(self.id.clone()));
                if let Some(name) = &self.name {
                    m.insert("name".into(), Value::from(name.clone()));
                }
                let kind = match body {
                    StepBody::Print(_) => "print_label",
                    StepBody::Batch(_) => "run_batch",
                    _ => "http_request",
                };
                m.insert("kind".into(), Value::from(kind));
                if let Some(p) = self.params() {
                    m.insert("params".into(), p);
                }
                let mut retry = self.retry_rest.clone();
                if let Some(n) = self.tries.to_value() {
                    retry.insert("max_attempts".into(), n);
                }
                if !retry.is_empty() {
                    m.insert("retry".into(), Value::Object(retry));
                }
                if let Some(n) = self.timeout_secs.get().and_then(|s| s.checked_mul(1000)) {
                    m.insert("timeout_ms".into(), Value::from(n));
                }
                if let Some(b) = self.idempotent {
                    m.insert("idempotent".into(), Value::from(b));
                }
                if let Some(o) = self.on_error {
                    m.insert("on_error".into(), Value::from(o.name()));
                }
                m
            }
        };
        if let Some(when) = when {
            m.insert("when".into(), when.clone());
        }
        Value::Object(m)
    }

    /// Read a step of a document. A step this version does not model whole is kept whole.
    fn parse(value: &Value, when: Option<&Value>) -> Self {
        Self::parse_editable(value, when).unwrap_or_else(|| {
            let mut raw = value.as_object().cloned().unwrap_or_default();
            raw.remove("when");
            let id = raw
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let name = raw.get("name").and_then(Value::as_str).map(str::to_owned);
            Self {
                name,
                when_raw: when.cloned(),
                ..Self::new(id, StepBody::Kept(raw))
            }
        })
    }

    fn parse_editable(value: &Value, when: Option<&Value>) -> Option<Self> {
        let m = value.as_object()?;
        let allowed = [
            "id",
            "name",
            "kind",
            "params",
            "when",
            "retry",
            "timeout_ms",
            "idempotent",
            "on_error",
        ];
        if !m.keys().all(|k| allowed.contains(&k.as_str())) {
            return None;
        }
        let params = m.get("params")?.as_object()?;
        let only = |names: &[&str]| params.keys().all(|k| names.contains(&k.as_str()));
        let text = |k: &str| params.get(k).map(|v| v.as_str().map(str::to_owned));
        let num = |k: &str| match params.get(k) {
            None => Some(Num::unset()),
            Some(v) => Some(Num::from_int(v.as_i64()?)),
        };
        let body = match m.get("kind")?.as_str()? {
            "print_label" if only(&["template", "printer", "data", "copies"]) => {
                StepBody::Print(PrintStep {
                    template: text("template")??,
                    printer: text("printer")??,
                    data: rows_from_value(params.get("data")?, false)?,
                    copies: num("copies")?,
                })
            }
            "run_batch" if only(&["template", "printer", "rows", "mapping", "chunk"]) => {
                StepBody::Batch(BatchStep {
                    template: text("template")??,
                    printer: text("printer")??,
                    rows: text("rows")??,
                    mapping: rows_from_value(params.get("mapping")?, true)?,
                    chunk: num("chunk")?,
                })
            }
            "http_request"
                if only(&[
                    "connection",
                    "method",
                    "path",
                    "query",
                    "headers",
                    "body",
                    "expect_status",
                    "idempotency_key",
                ]) =>
            {
                StepBody::Http(HttpStep {
                    connection: text("connection")??,
                    method: HttpMethod::from_name(&text("method")??)?,
                    address: text("path")??,
                    query: match params.get("query") {
                        None => Vec::new(),
                        Some(v) => rows_from_value(v, false)?,
                    },
                    headers: match params.get("headers") {
                        None => Vec::new(),
                        Some(v) => rows_from_value(v, true)?,
                    },
                    body: match params.get("body") {
                        None => None,
                        Some(Value::String(s)) => Some(Body::Text(s.clone())),
                        Some(v @ (Value::Object(_) | Value::Array(_))) => {
                            Some(Body::Json(v.clone()))
                        }
                        Some(_) => return None,
                    },
                    expect_status: params.get("expect_status").cloned(),
                    repeat_protect: match params.get("idempotency_key") {
                        None => None,
                        Some(v) => Some(v.as_bool()?),
                    },
                })
            }
            _ => return None,
        };
        let (tries, retry_rest) = match m.get("retry") {
            None => (Num::unset(), Map::new()),
            Some(v) => {
                let mut rest = v.as_object()?.clone();
                let tries = match rest.remove("max_attempts") {
                    None => Num::unset(),
                    Some(n) => Num::from_int(n.as_i64()?),
                };
                (tries, rest)
            }
        };
        let timeout_secs = match m.get("timeout_ms") {
            None => Num::unset(),
            Some(v) => {
                let ms = v.as_i64()?;
                if ms % 1000 != 0 {
                    return None;
                }
                Num::from_int(ms / 1000)
            }
        };
        Some(Self {
            id: m.get("id")?.as_str()?.to_owned(),
            name: match m.get("name") {
                None => None,
                Some(v) => Some(v.as_str()?.to_owned()),
            },
            body,
            timeout_secs,
            tries,
            on_error: match m.get("on_error") {
                None => None,
                Some(v) => Some(OnError::from_name(v.as_str()?)?),
            },
            idempotent: match m.get("idempotent") {
                None => None,
                Some(v) => Some(v.as_bool()?),
            },
            retry_rest,
            when_raw: when.cloned(),
        })
    }
}

/// Which kind of step to add.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepKind {
    /// Print a label.
    Print,
    /// Print a batch.
    Batch,
    /// Call a web service.
    Http,
}

impl StepKind {
    /// The kinds a person can add.
    pub const ALL: [Self; 3] = [Self::Print, Self::Batch, Self::Http];

    /// The name of the choice.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Print => "Print a label",
            Self::Batch => "Print a batch",
            Self::Http => "Call a web service",
        }
    }
}

// ---- the draft -----------------------------------------------------------------------------------

/// A flow as the builder edits it.
#[derive(Clone, Debug, PartialEq)]
pub struct FlowDraft {
    /// The flow's id (its slug); typed for a new flow, fixed for an existing one.
    pub id: String,
    /// The name.
    pub name: String,
    /// The description, if any.
    pub description: Option<String>,
    /// The revision the document carried when it was read (0 for a new flow).
    pub revision: u32,
    /// Which revisions the daemon held then.
    pub basis: Basis,
    /// What starts the flow.
    pub trigger: TriggerDraft,
    /// The "Only when" block: the same condition on every step. `None`: no checks.
    pub checks: Checks,
    /// The steps have conditions of their own, kept as they are; the block is read-only.
    pub per_step_conditions: bool,
    /// The steps.
    pub steps: Vec<StepDraft>,
    /// This flow's own lower limit of labels per run; unset uses the computer's.
    pub limit_per_run: Num,
    /// This flow's own lower limit of labels per day.
    pub limit_per_day: Num,
    limits_rest: Map<String, Value>,
    limits_present: bool,
    requires: Map<String, Value>,
    requires_present: bool,
    rest: Map<String, Value>,
}

/// One section of `requires` with the aliases it had before an edit, has now, and declares.
type Section<'a> = (
    &'a str,
    &'a BTreeSet<String>,
    &'a BTreeSet<String>,
    &'a BTreeSet<String>,
);

/// The aliases a draft uses.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Refs {
    /// Connection aliases.
    pub connections: BTreeSet<String>,
    /// Printer aliases.
    pub printers: BTreeSet<String>,
    /// Template aliases.
    pub templates: BTreeSet<String>,
}

/// A list of a step that has rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowList {
    /// The label fields of a printed label.
    Data,
    /// The label fields of a printed batch.
    Mapping,
    /// The query values of a request.
    Query,
    /// The headers of a request.
    Headers,
}

/// A change to one step.
#[derive(Clone, Debug, PartialEq)]
pub enum StepEdit {
    /// The step's name.
    Name(String),
    /// The label design (an alias).
    Template(String),
    /// The printer (an alias).
    Printer(String),
    /// The copies.
    Copies(String),
    /// The path of the rows of a batch.
    Rows(String),
    /// The group size of a batch.
    Chunk(String),
    /// The connection of a request (an alias).
    Connection(String),
    /// The method.
    Method(HttpMethod),
    /// The address.
    Path(String),
    /// The message body, as typed.
    Body(String),
    /// "Safe to repeat".
    RepeatProtect(bool),
    /// Add an empty row to a list.
    AddRow(RowList),
    /// Remove a row.
    RemoveRow(RowList, usize),
    /// Change a row's name.
    RowKey(RowList, usize, String),
    /// Change a row's value.
    RowValue(RowList, usize, String),
    /// Change what kind of value a row holds.
    RowKind(RowList, usize, ValueKind),
    /// Seconds before the step gives up.
    Timeout(String),
    /// Tries.
    Tries(String),
    /// What to do on failure.
    OnError(Option<OnError>),
}

/// A change to the draft: the whole vocabulary of the screen's controls.
#[derive(Clone, Debug, PartialEq)]
pub enum Edit {
    /// The flow's name.
    Name(String),
    /// The description.
    Description(String),
    /// The id of a new flow.
    Slug(String),
    /// What starts the flow (a new start replaces the old one).
    TriggerKind(TriggerKind),
    /// The start's connection (an alias).
    TriggerConnection(String),
    /// The event or resource.
    Topic(String),
    /// The order field (a field of the incoming data).
    BusinessKey(String),
    /// The version field.
    VersionKey(String),
    /// Seconds between catch-up checks.
    Reconcile(String),
    /// The interval, with its unit.
    Every(String, EveryUnit),
    /// Add a single check into the group at the path.
    AddCheck(Vec<usize>),
    /// Add a group into the group at the path.
    AddGroup(Vec<usize>),
    /// Remove the node at the path.
    RemoveCheck(Vec<usize>),
    /// "all of" or "any of" for the group at the path.
    GroupMode(Vec<usize>, bool),
    /// The field of the check at the path.
    CheckField(Vec<usize>, String),
    /// What the check at the path says.
    CheckOp(Vec<usize>, LeafOp),
    /// The value of the check at the path.
    CheckValue(Vec<usize>, String),
    /// The kind of the value of the check at the path.
    CheckValueKind(Vec<usize>, ValueKind),
    /// Add a step.
    AddStep(StepKind),
    /// Remove a step.
    RemoveStep(usize),
    /// Move a step up (earlier) or down.
    MoveStep(usize, bool),
    /// Change a step.
    Step(usize, StepEdit),
    /// This flow's own limit of labels per run.
    LimitPerRun(String),
    /// This flow's own limit of labels per day.
    LimitPerDay(String),
}

/// What happened to an edit.
#[derive(Clone, Debug, PartialEq)]
pub enum EditOutcome {
    /// The draft changed.
    Applied,
    /// The edit was refused and why; the draft changed only to clear what was refused.
    Refused(Refusal),
    /// Nothing at the place the edit names.
    Ignored,
}

/// Why an edit was refused.
#[derive(Clone, Debug, PartialEq)]
pub enum Refusal {
    /// A header or query value that looks like a credential. The row and its value were removed.
    SecretValue {
        /// The step.
        step: usize,
        /// The name of the header or query value that was refused.
        name: DisplayText,
    },
    /// A limit of the checks.
    Checks(CheckLimit),
    /// More than [`MAX_STEPS`] steps.
    TooManySteps,
    /// More than [`MAX_ROWS`] rows.
    TooManyRows,
    /// The draft is read-only.
    ReadOnly,
}

impl Refusal {
    /// The fixed sentence.
    #[must_use]
    pub const fn sentence(&self) -> &'static str {
        match self {
            Self::SecretValue { .. } => {
                "That value was not saved. Flow files never contain keys or passwords. The connection adds them when the flow calls the shop."
            }
            Self::Checks(CheckLimit::TooManyChecks) => {
                "A flow can have up to 20 checks. Remove one to add another."
            }
            Self::Checks(CheckLimit::TooDeep) => "Groups can be nested up to 4 deep.",
            Self::Checks(CheckLimit::GroupFull) => "A group can hold up to 16 entries.",
            Self::Checks(CheckLimit::NoSuchPlace) => "That place is no longer there.",
            Self::TooManySteps => "A flow can have up to 50 steps.",
            Self::TooManyRows => "That list is full.",
            Self::ReadOnly => "This flow is read-only.",
        }
    }
}

impl FlowDraft {
    /// A new, empty flow: started by a person, no checks, no steps.
    #[must_use]
    pub fn new_flow() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            description: None,
            revision: 0,
            basis: Basis::default(),
            trigger: TriggerDraft::new(TriggerKind::Manual),
            checks: None,
            per_step_conditions: false,
            steps: Vec::new(),
            limit_per_run: Num::unset(),
            limit_per_day: Num::unset(),
            limits_rest: Map::new(),
            limits_present: false,
            requires: Map::new(),
            requires_present: false,
            rest: Map::new(),
        }
    }

    /// A copy of this flow as a new one: a new id, a new name, no revisions.
    #[must_use]
    pub fn duplicate_as(&self, id: &str) -> Self {
        let mut copy = self.clone();
        copy.id = id.to_owned();
        let name = format!("{} (copy)", self.name);
        copy.name = name.chars().take(NAME_CHARS).collect();
        copy.revision = 0;
        copy.basis = Basis::default();
        copy
    }

    /// Read a document. `basis` says which revisions the daemon holds.
    ///
    /// # Errors
    ///
    /// [`ReadOnlyReason`] when the document cannot be edited here.
    pub fn from_document(doc: &Value, basis: Basis) -> Result<Self, ReadOnlyReason> {
        let mut map = doc
            .as_object()
            .ok_or(ReadOnlyReason::NotUnderstood)?
            .clone();
        if map.remove("format").as_ref().and_then(Value::as_str) != Some("reyin-flow")
            || map.remove("format_version").and_then(|v| v.as_i64()) != Some(1)
        {
            return Err(ReadOnlyReason::NotUnderstood);
        }
        let take_str = |map: &mut Map<String, Value>, key: &str| {
            map.remove(key)
                .and_then(|v| v.as_str().map(str::to_owned))
                .ok_or(ReadOnlyReason::NotUnderstood)
        };
        let id = take_str(&mut map, "id")?;
        let name = take_str(&mut map, "name")?;
        let description = match map.remove("description") {
            None => None,
            Some(v) => Some(
                v.as_str()
                    .map(str::to_owned)
                    .ok_or(ReadOnlyReason::NotUnderstood)?,
            ),
        };
        let revision = map
            .remove("revision")
            .and_then(|v| v.as_u64())
            .and_then(|n| u32::try_from(n).ok())
            .ok_or(ReadOnlyReason::NotUnderstood)?;
        let trigger = map.remove("trigger").ok_or(ReadOnlyReason::NotUnderstood)?;
        let trigger = TriggerDraft::parse(&trigger).ok_or(ReadOnlyReason::UnknownTrigger)?;
        let steps_json = match map.remove("steps") {
            Some(Value::Array(list)) => list,
            _ => return Err(ReadOnlyReason::NotUnderstood),
        };
        if steps_json.iter().any(|s| !s.is_object()) {
            return Err(ReadOnlyReason::NotUnderstood);
        }
        for step in &steps_json {
            let kind = step.get("kind").and_then(Value::as_str);
            if !matches!(
                kind,
                Some("print_label" | "run_batch" | "http_request" | "set_variable" | "notify")
            ) {
                return Err(ReadOnlyReason::UnknownStepKind);
            }
        }
        let (requires, requires_present) = match map.remove("requires") {
            None => (Map::new(), false),
            Some(Value::Object(m)) => (m, true),
            Some(_) => return Err(ReadOnlyReason::NotUnderstood),
        };
        let (mut limits, limits_present) = match map.remove("limits") {
            None => (Map::new(), false),
            Some(Value::Object(m)) => (m, true),
            Some(_) => return Err(ReadOnlyReason::NotUnderstood),
        };
        let mut limit = |key: &str| match limits.remove(key) {
            None => Ok(Num::unset()),
            Some(v) => v
                .as_i64()
                .map(Num::from_int)
                .ok_or(ReadOnlyReason::NotUnderstood),
        };
        let limit_per_run = limit("max_prints_per_run")?;
        let limit_per_day = limit("max_prints_per_day")?;

        // The condition: one for the whole flow when every step has the same one.
        let whens: Vec<Option<&Value>> = steps_json.iter().map(|s| s.get("when")).collect();
        let shared = whens.windows(2).all(|w| w[0] == w[1]);
        let (checks, per_step_conditions) = if shared {
            (
                whens.first().copied().flatten().map(CheckNode::from_value),
                false,
            )
        } else {
            (None, true)
        };
        let steps = steps_json
            .iter()
            .zip(&whens)
            .map(|(s, w)| StepDraft::parse(s, if shared { None } else { *w }))
            .collect();
        Ok(Self {
            id,
            name,
            description,
            revision,
            basis,
            trigger,
            checks,
            per_step_conditions,
            steps,
            limit_per_run,
            limit_per_day,
            limits_rest: limits,
            limits_present,
            requires,
            requires_present,
            rest: map,
        })
    }

    fn build(&self, revision: u32) -> Value {
        let mut m = self.rest.clone();
        m.insert("format".into(), Value::from("reyin-flow"));
        m.insert("format_version".into(), Value::from(1));
        m.insert("id".into(), Value::from(self.id.clone()));
        m.insert("name".into(), Value::from(self.name.clone()));
        if let Some(d) = &self.description {
            m.insert("description".into(), Value::from(d.clone()));
        }
        m.insert("revision".into(), Value::from(revision));
        if self.requires_present || !self.requires.is_empty() {
            m.insert("requires".into(), Value::Object(self.requires.clone()));
        }
        m.insert("trigger".into(), self.trigger.to_value());
        let when = if self.per_step_conditions {
            None
        } else {
            self.checks.as_ref().map(CheckNode::to_value)
        };
        let steps = self
            .steps
            .iter()
            .map(|s| {
                let own = s.when_raw.as_ref();
                s.to_value(if self.per_step_conditions {
                    own
                } else {
                    when.as_ref()
                })
            })
            .collect();
        m.insert("steps".into(), Value::Array(steps));
        let mut limits = self.limits_rest.clone();
        if let Some(n) = self.limit_per_run.to_value() {
            limits.insert("max_prints_per_run".into(), n);
        }
        if let Some(n) = self.limit_per_day.to_value() {
            limits.insert("max_prints_per_day".into(), n);
        }
        if self.limits_present || !limits.is_empty() {
            m.insert("limits".into(), Value::Object(limits));
        }
        Value::Object(m)
    }

    /// The document as it was read, with the edits made since.
    #[must_use]
    pub fn to_document(&self) -> Value {
        self.build(self.revision)
    }

    /// The revision a save writes: the stored revision plus one, or the document's own for a flow
    /// that is only held (and 1 for a new one).
    #[must_use]
    pub fn save_revision(&self) -> u32 {
        match self.basis.stored {
            Some(stored) => stored.saturating_add(1),
            None => self.revision.max(1),
        }
    }

    /// The document that is validated and put: [`FlowDraft::to_document`] with the next revision.
    #[must_use]
    pub fn for_save(&self) -> Value {
        self.build(self.save_revision())
    }

    /// The `expected_revision` of a put: the stored revision, if the flow has one.
    #[must_use]
    pub const fn expected_revision(&self) -> Option<u32> {
        self.basis.stored
    }

    /// The size of the document that would be saved, in bytes.
    #[must_use]
    pub fn document_bytes(&self) -> usize {
        self.for_save().to_string().len()
    }

    /// Whether the document is small enough to send (32 KiB).
    #[must_use]
    pub fn fits_the_limit(&self) -> bool {
        self.document_bytes() <= FLOW_DOC_MAX_BYTES
    }

    /// Whether the flow has a step that prints.
    #[must_use]
    pub fn prints(&self) -> bool {
        self.steps.iter().any(|s| {
            matches!(s.body, StepBody::Print(_) | StepBody::Batch(_)) || kept_prints(&s.body)
        })
    }

    /// The aliases the flow uses.
    #[must_use]
    pub fn refs(&self) -> Refs {
        let mut r = Refs::default();
        let add = |set: &mut BTreeSet<String>, alias: &str| {
            if !alias.is_empty() {
                set.insert(alias.to_owned());
            }
        };
        if let Some(c) = self.trigger.connection() {
            add(&mut r.connections, c);
        }
        for step in &self.steps {
            match &step.body {
                StepBody::Print(p) => {
                    add(&mut r.templates, &p.template);
                    add(&mut r.printers, &p.printer);
                }
                StepBody::Batch(b) => {
                    add(&mut r.templates, &b.template);
                    add(&mut r.printers, &b.printer);
                }
                StepBody::Http(h) => add(&mut r.connections, &h.connection),
                // A step kept as it is still names aliases (a `notify` on the shop's connection):
                // they stay declared when an edit stops using them elsewhere.
                StepBody::Kept(raw) => {
                    let params = raw.get("params");
                    let text = |key: &str| params.and_then(|p| p.get(key)).and_then(Value::as_str);
                    if let Some(c) = text("connection").filter(|c| *c != "local") {
                        add(&mut r.connections, c);
                    }
                    if let Some(t) = text("template") {
                        add(&mut r.templates, t);
                    }
                    if let Some(p) = text("printer") {
                        add(&mut r.printers, p);
                    }
                }
            }
        }
        r
    }

    /// The aliases the document declares (`requires`).
    #[must_use]
    pub fn declared(&self) -> Refs {
        let list = |section: &str| -> BTreeSet<String> {
            self.requires
                .get(section)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|e| e.get("alias").and_then(Value::as_str).map(str::to_owned))
                .collect()
        };
        Refs {
            connections: list("connections"),
            printers: list("printers"),
            templates: list("templates"),
        }
    }

    /// Declare what is newly used and drop what an edit stopped using; what the document declared
    /// and the flow never used stays.
    fn sync_requires(&mut self, before: &Refs, choices: &Choices) {
        let after = self.refs();
        let declared = self.declared();
        let sections: [Section<'_>; 3] = [
            (
                "connections",
                &before.connections,
                &after.connections,
                &declared.connections,
            ),
            (
                "printers",
                &before.printers,
                &after.printers,
                &declared.printers,
            ),
            (
                "templates",
                &before.templates,
                &after.templates,
                &declared.templates,
            ),
        ];
        let mut changes: Vec<(&str, Vec<String>, Vec<String>)> = Vec::new();
        for (section, was, now, have) in sections {
            let drop: Vec<String> = was.difference(now).cloned().collect();
            // Only what this edit started to use: an alias a kept step names without declaring it is
            // the document's problem (the service reports it), not guessed here with a made-up kind.
            let add: Vec<String> = now
                .difference(have)
                .filter(|a| !was.contains(*a))
                .cloned()
                .collect();
            changes.push((section, drop, add));
        }
        for (section, drop, add) in changes {
            if drop.is_empty() && add.is_empty() {
                continue;
            }
            let entry = self
                .requires
                .entry(section.to_owned())
                .or_insert_with(|| Value::Array(Vec::new()));
            let Some(list) = entry.as_array_mut() else {
                continue;
            };
            list.retain(|e| {
                !e.get("alias")
                    .and_then(Value::as_str)
                    .is_some_and(|a| drop.iter().any(|d| d == a))
            });
            for alias in add {
                let mut e = Map::new();
                e.insert("alias".into(), Value::from(alias.clone()));
                if section == "connections" {
                    let kind = choices.kind_of(&alias).unwrap_or("http");
                    e.insert("kind".into(), Value::from(kind));
                }
                list.push(Value::Object(e));
            }
            if list.is_empty() {
                self.requires.remove(section);
            }
        }
        if self.requires.is_empty() && !self.requires_present {
            self.requires = Map::new();
        }
    }

    /// The next id for a new step ("step-1", "step-2", ...).
    fn next_step_id(&self) -> String {
        (1..)
            .map(|n| format!("step-{n}"))
            .find(|id| !self.steps.iter().any(|s| &s.id == id))
            .unwrap_or_default()
    }

    /// Change the draft. The aliases `requires` declares follow the references the edit changed.
    pub fn apply(&mut self, edit: Edit, choices: &Choices) -> EditOutcome {
        let before = self.refs();
        let outcome = self.apply_inner(edit, choices);
        if outcome != EditOutcome::Ignored {
            self.sync_requires(&before, choices);
        }
        outcome
    }

    fn apply_inner(&mut self, edit: Edit, choices: &Choices) -> EditOutcome {
        match edit {
            Edit::Name(t) => self.name = t,
            Edit::Description(t) => self.description = (!t.is_empty()).then_some(t),
            Edit::Slug(t) => {
                // A flow that exists keeps its id.
                if self.basis.stored.is_some() || self.basis.held.is_some() {
                    return EditOutcome::Ignored;
                }
                self.id = t;
            }
            Edit::TriggerKind(kind) => {
                if self.trigger.kind() != kind {
                    self.trigger = TriggerDraft::new(kind);
                }
            }
            Edit::TriggerConnection(a) => match &mut self.trigger {
                TriggerDraft::Webhook { connection, .. }
                | TriggerDraft::Poll { connection, .. } => {
                    *connection = a;
                }
                _ => return EditOutcome::Ignored,
            },
            Edit::Topic(t) => match &mut self.trigger {
                TriggerDraft::Webhook { topic, .. } => *topic = t,
                TriggerDraft::Poll { resource, .. } => *resource = t,
                _ => return EditOutcome::Ignored,
            },
            Edit::BusinessKey(t) => match &mut self.trigger {
                TriggerDraft::Webhook { business_key, .. }
                | TriggerDraft::Poll { business_key, .. } => *business_key = full_path(&t),
                _ => return EditOutcome::Ignored,
            },
            Edit::VersionKey(t) => match &mut self.trigger {
                TriggerDraft::Webhook { version_key, .. }
                | TriggerDraft::Poll { version_key, .. } => *version_key = full_path(&t),
                _ => return EditOutcome::Ignored,
            },
            Edit::Reconcile(t) => match &mut self.trigger {
                TriggerDraft::Webhook { reconcile, .. } => *reconcile = Num::new(&t),
                _ => return EditOutcome::Ignored,
            },
            Edit::Every(text, unit) => match &mut self.trigger {
                TriggerDraft::Poll { every, .. } | TriggerDraft::Schedule { every } => {
                    *every = Every {
                        text: Num::new(&text),
                        unit,
                    };
                }
                _ => return EditOutcome::Ignored,
            },
            Edit::AddCheck(at) => {
                return self.check_op(|c| add_check(c, &at, CheckNode::new_compare()));
            }
            Edit::AddGroup(at) => {
                return self.check_op(|c| add_check(c, &at, CheckNode::new_group()));
            }
            Edit::RemoveCheck(at) => return self.check_op(|c| remove_check(c, &at)),
            Edit::GroupMode(at, any) => match self.checks.as_mut().and_then(|c| c.at_mut(&at)) {
                Some(CheckNode::Group { any: a, .. }) => *a = any,
                _ => return EditOutcome::Ignored,
            },
            Edit::CheckField(at, text) => match self.checks.as_mut().and_then(|c| c.at_mut(&at)) {
                Some(CheckNode::Compare { path, .. } | CheckNode::Exists { path, .. }) => {
                    *path = full_path(&text);
                }
                _ => return EditOutcome::Ignored,
            },
            Edit::CheckOp(at, op) => match self.checks.as_mut().and_then(|c| c.at_mut(&at)) {
                Some(node) if node.leaf_op().is_some() => set_leaf_op(node, op),
                _ => return EditOutcome::Ignored,
            },
            Edit::CheckValue(at, text) => match self.checks.as_mut().and_then(|c| c.at_mut(&at)) {
                Some(CheckNode::Compare { op, value, .. }) => {
                    if op.needs_number() {
                        *value = Operand::sized(&text);
                    } else {
                        value.text = text;
                    }
                }
                _ => return EditOutcome::Ignored,
            },
            Edit::CheckValueKind(at, kind) => {
                match self.checks.as_mut().and_then(|c| c.at_mut(&at)) {
                    Some(CheckNode::Compare { op, value, .. }) if !op.needs_number() => {
                        value.change_kind(kind);
                    }
                    _ => return EditOutcome::Ignored,
                }
            }
            Edit::AddStep(kind) => {
                if self.steps.len() >= MAX_STEPS {
                    return EditOutcome::Refused(Refusal::TooManySteps);
                }
                let id = self.next_step_id();
                let body = match kind {
                    StepKind::Print => StepBody::Print(PrintStep {
                        template: String::new(),
                        printer: String::new(),
                        data: Vec::new(),
                        copies: Num::unset(),
                    }),
                    StepKind::Batch => StepBody::Batch(BatchStep {
                        template: String::new(),
                        printer: String::new(),
                        rows: String::new(),
                        mapping: Vec::new(),
                        chunk: Num::unset(),
                    }),
                    StepKind::Http => StepBody::Http(HttpStep {
                        connection: String::new(),
                        method: HttpMethod::Post,
                        address: String::new(),
                        query: Vec::new(),
                        headers: Vec::new(),
                        body: None,
                        expect_status: None,
                        repeat_protect: None,
                    }),
                };
                self.steps.push(StepDraft::new(id, body));
            }
            Edit::RemoveStep(i) => {
                if i >= self.steps.len() {
                    return EditOutcome::Ignored;
                }
                self.steps.remove(i);
            }
            Edit::MoveStep(i, up) => {
                let to = if up { i.checked_sub(1) } else { Some(i + 1) };
                match to {
                    Some(to) if i < self.steps.len() && to < self.steps.len() => {
                        self.steps.swap(i, to);
                    }
                    _ => return EditOutcome::Ignored,
                }
            }
            Edit::Step(i, edit) => return self.step_edit(i, edit, choices),
            Edit::LimitPerRun(t) => self.limit_per_run = Num::new(&t),
            Edit::LimitPerDay(t) => self.limit_per_day = Num::new(&t),
        }
        EditOutcome::Applied
    }

    fn check_op(&mut self, op: impl FnOnce(&mut Checks) -> Result<(), CheckLimit>) -> EditOutcome {
        if self.per_step_conditions {
            return EditOutcome::Refused(Refusal::ReadOnly);
        }
        match op(&mut self.checks) {
            Ok(()) => EditOutcome::Applied,
            Err(CheckLimit::NoSuchPlace) => EditOutcome::Ignored,
            Err(limit) => EditOutcome::Refused(Refusal::Checks(limit)),
        }
    }

    fn step_edit(&mut self, index: usize, edit: StepEdit, choices: &Choices) -> EditOutcome {
        let Some(step) = self.steps.get_mut(index) else {
            return EditOutcome::Ignored;
        };
        if !step.editable() {
            return EditOutcome::Refused(Refusal::ReadOnly);
        }
        match edit {
            StepEdit::Name(t) => step.name = (!t.is_empty()).then_some(t),
            StepEdit::Timeout(t) => step.timeout_secs = Num::new(&t),
            StepEdit::Tries(t) => step.tries = Num::new(&t),
            StepEdit::OnError(o) => step.on_error = o,
            StepEdit::Template(a) => match &mut step.body {
                StepBody::Print(p) => {
                    // A design's variables become the label fields to fill, when none are set.
                    if p.data.is_empty() {
                        p.data = choices.variables_of(&a);
                    }
                    p.template = a;
                }
                StepBody::Batch(b) => {
                    if b.mapping.is_empty() {
                        b.mapping = choices.variables_of(&a);
                    }
                    b.template = a;
                }
                _ => return EditOutcome::Ignored,
            },
            StepEdit::Printer(a) => match &mut step.body {
                StepBody::Print(PrintStep { printer, .. })
                | StepBody::Batch(BatchStep { printer, .. }) => *printer = a,
                _ => return EditOutcome::Ignored,
            },
            StepEdit::Copies(t) => match &mut step.body {
                StepBody::Print(p) => p.copies = Num::new(&t),
                _ => return EditOutcome::Ignored,
            },
            StepEdit::Rows(t) => match &mut step.body {
                StepBody::Batch(b) => b.rows = full_path(&t),
                _ => return EditOutcome::Ignored,
            },
            StepEdit::Chunk(t) => match &mut step.body {
                StepBody::Batch(b) => b.chunk = Num::new(&t),
                _ => return EditOutcome::Ignored,
            },
            StepEdit::Connection(a) => match &mut step.body {
                StepBody::Http(h) => h.connection = a,
                _ => return EditOutcome::Ignored,
            },
            StepEdit::Method(m) => match &mut step.body {
                StepBody::Http(h) => h.method = m,
                _ => return EditOutcome::Ignored,
            },
            StepEdit::Path(t) => match &mut step.body {
                StepBody::Http(h) => h.address = t,
                _ => return EditOutcome::Ignored,
            },
            StepEdit::Body(t) => match &mut step.body {
                StepBody::Http(h) => h.body = Body::from_typed(&t),
                _ => return EditOutcome::Ignored,
            },
            StepEdit::RepeatProtect(b) => match &mut step.body {
                StepBody::Http(h) => h.repeat_protect = Some(b),
                _ => return EditOutcome::Ignored,
            },
            StepEdit::AddRow(list) => {
                let Some(rows) = rows_of(&mut step.body, list) else {
                    return EditOutcome::Ignored;
                };
                if rows.len() >= MAX_ROWS {
                    return EditOutcome::Refused(Refusal::TooManyRows);
                }
                rows.push(Row::text("", ""));
            }
            StepEdit::RemoveRow(list, row) => {
                let Some(rows) = rows_of(&mut step.body, list) else {
                    return EditOutcome::Ignored;
                };
                if row >= rows.len() {
                    return EditOutcome::Ignored;
                }
                rows.remove(row);
            }
            StepEdit::RowKey(list, row, text) => {
                let Some(rows) = rows_of(&mut step.body, list) else {
                    return EditOutcome::Ignored;
                };
                let Some(r) = rows.get_mut(row) else {
                    return EditOutcome::Ignored;
                };
                r.key = text;
                if let Some(refusal) = secret_rule(list, r) {
                    rows.remove(row);
                    return EditOutcome::Refused(Refusal::SecretValue {
                        step: index,
                        name: refusal,
                    });
                }
            }
            StepEdit::RowValue(list, row, text) => {
                let Some(rows) = rows_of(&mut step.body, list) else {
                    return EditOutcome::Ignored;
                };
                let Some(r) = rows.get_mut(row) else {
                    return EditOutcome::Ignored;
                };
                if matches!(list, RowList::Mapping | RowList::Headers) {
                    r.value = Operand::text(&text);
                } else {
                    r.value.text = text;
                }
                if let Some(name) = secret_rule(list, r) {
                    // The value is cleared with its row: nothing of it stays in state.
                    rows.remove(row);
                    return EditOutcome::Refused(Refusal::SecretValue { step: index, name });
                }
            }
            StepEdit::RowKind(list, row, kind) => {
                let Some(rows) = rows_of(&mut step.body, list) else {
                    return EditOutcome::Ignored;
                };
                match rows.get_mut(row) {
                    Some(r) if matches!(list, RowList::Data | RowList::Query) => {
                        r.value.change_kind(kind);
                    }
                    _ => return EditOutcome::Ignored,
                }
            }
        }
        EditOutcome::Applied
    }
}

fn kept_prints(body: &StepBody) -> bool {
    matches!(body, StepBody::Kept(m) if matches!(
        m.get("kind").and_then(Value::as_str),
        Some("print_label" | "run_batch")
    ))
}

fn rows_of(body: &mut StepBody, list: RowList) -> Option<&mut Vec<Row>> {
    match (body, list) {
        (StepBody::Print(p), RowList::Data) => Some(&mut p.data),
        (StepBody::Batch(b), RowList::Mapping) => Some(&mut b.mapping),
        (StepBody::Http(h), RowList::Query) => Some(&mut h.query),
        (StepBody::Http(h), RowList::Headers) => Some(&mut h.headers),
        _ => None,
    }
}

/// Whether a header or query row breaks the credential rules; the cleaned name for the notice.
fn secret_rule(list: RowList, row: &Row) -> Option<DisplayText> {
    let has_value = !row.value.text.is_empty();
    let refused = match (list, name_rule(&row.key)) {
        (RowList::Headers, Some(NameRule::Forbidden)) => true,
        (RowList::Headers | RowList::Query, Some(NameRule::LooksLikeCredential)) => has_value,
        _ => false,
    };
    refused.then(|| display_text(&row.key, 60))
}

impl Operand {
    /// Change the kind and keep the value where it fits: text to number keeps a whole number,
    /// anything to yes or no starts at no, anything to text keeps the text.
    pub fn change_kind(&mut self, kind: ValueKind) {
        let text = std::mem::take(&mut self.text);
        self.text = match kind {
            ValueKind::Text | ValueKind::Number => text,
            ValueKind::YesNo => {
                if text == "true" {
                    text
                } else {
                    "false".to_owned()
                }
            }
        };
        self.kind = kind;
    }
}

/// What the aliases of two lists say about a mismatch between a draft and a choice list (used by
/// the screen to find a reference the computer does not know).
#[must_use]
pub fn unknown_aliases(draft: &FlowDraft, choices: &Choices) -> Refs {
    let used = draft.refs();
    Refs {
        connections: used
            .connections
            .into_iter()
            .filter(|a| !choices.has_connection(a))
            .collect(),
        printers: used
            .printers
            .into_iter()
            .filter(|a| !choices.has_printer(a))
            .collect(),
        templates: used
            .templates
            .into_iter()
            .filter(|a| !choices.has_template(a))
            .collect(),
    }
}
