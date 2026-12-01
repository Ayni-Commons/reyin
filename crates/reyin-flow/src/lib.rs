//! `reyin-flow`: Reyin automation flows. This slice has the flow definition model,
//! the strict file parser, the validator, the canonical form with its hash and the
//! capability summary, the pure evaluators of the flow language in [`lang`] (paths,
//! conditions and interpolation), and the host traits in [`ports`] (clock, random source,
//! secret store, print port, run and flow stores, trigger sink and source, action
//! executor) with, under the `testing` feature, fakes and in-memory stores in `testing`, and
//! the flow engine in [`engine`] (intake with dedupe by business key and version, the only
//! retrier, idempotency keys, timeouts, cancellation, print safety). There is no network
//! and no database here.
//!
//! A flow file is JSON (`.reyinflow.json`), at most 32 KiB. It is untrusted input: it
//! may come from a stranger. The parser therefore
//!
//! * checks the size, the byte order mark, UTF-8, nesting depth, integer range and
//!   string content before it trusts the next step;
//! * refuses duplicate keys, unknown fields, floating-point numbers, control and
//!   direction-control characters and lone surrogates;
//! * has no way to carry a secret: there is no secret form, a credential written as a
//!   literal value is refused, and a header such as `Authorization` cannot be set;
//! * never repeats a value from the file in an error message (messages are fixed
//!   sentences; pointers hide unusual or credential-looking key names).
//!
//! Deferred and refused with the stable issue code `deferred_feature` (or
//! `deferred_trigger`): `for_each`, `on_failure`, cron schedules and the `file_watch`
//! trigger. A JSON Schema file is not shipped yet.
//!
//! # Readings chosen where the format text is open
//!
//! Each is the stricter reading; a later format version can relax it.
//!
//! * Every decoded character below U+0020 is refused, escaped or not (so no `\n` in a
//!   string), as are all C1 controls, the bidirectional marks U+061C, U+200E and
//!   U+200F, and U+FEFF, besides the characters the format lists.
//! * A missing field is reported at the object that lacks it; an unknown field at the
//!   field. Step ids that do not exist in `steps.<id>` paths are `forward_reference`.
//! * A path counts its root among the 12 segments; `trigger`, `vars`, `steps` and `run`
//!   need at least one more segment.
//! * `business_key` is optional in the file and required (`missing_business_key`) only
//!   for a webhook or poll flow with a printing step.
//! * Header values are literal: a `{{` in one is `bad_value`. Besides the four named
//!   headers, framing headers (`content-length`, `transfer-encoding`, `connection`,
//!   `set-cookie`) are `forbidden_header`; any header or query key whose name contains
//!   `token`, `secret`, `key`, `password`, `passwd`, `signature` or `credential` is
//!   `literal_secret` with a literal value.
//! * Request paths must start with a literal `/`; percent-encoded dots, slashes,
//!   backslashes, NUL, `#`, `?` and `@` in the literal part are `url_not_allowed`.
//! * `idempotent: true` is accepted on `print_label`, `run_batch`, `set_variable`, and
//!   on `http_request` with `GET`, `PUT`, `DELETE` or `idempotency_key: true`; never
//!   on `notify`.
//! * `starts_with` and `ends_with` take a string operand.
//! * `host::validate_against_host` refuses by default: a host that does not say a field
//!   is exportable, or that a template has no raw element, gets the refusal.
//!
//! * Outbound fields are traced to their source: a payload field copied through
//!   `set_variable` or an earlier step is reported (and asked about) under its original
//!   `trigger.payload` path; a response forwarded to another connection and a value
//!   that cannot be traced are refused unless the host allows them.
//! * Credential names are a heuristic. The format's "name contains `key`" rule is
//!   applied literally, so names such as `keyboard` or `monkey` are refused with a literal
//!   value; names written with look-alike Unicode letters, abbreviations such as `pw1`
//!   and other languages are not recognised (the value-shape and entropy rules still
//!   apply to their values).
//! * Besides `trigger.payload`, a flow may read exactly `trigger.source`, `trigger.topic`
//!   and `trigger.received_at`, and `run.id`, `run.flow`, `run.started_at` and
//!   `run.mode`; any other `trigger` or `run` path is `bad_path`. This metadata is not
//!   payload data: it is not listed as an outbound field and the host is not asked
//!   about it. `business_key`, `version_key` and `history` paths still start with
//!   `trigger.payload`.
//! * An alias cannot be `local` (reserved for local notifications); `business_key` and
//!   `version_key` name a field below `trigger.payload`; `idempotent: false` is refused
//!   on `print_label` and `run_batch`, which are always idempotent.
//! * `thiserror` is a direct dependency although the first dependency list of the design
//!   did not name it; that list is amended to include `thiserror` (decided by
//!   delegation). `zeroize` (for the secret value) and `tokio` with only the `sync` and
//!   `time` features (the cancel token and the system clock) are declared now that the
//!   host traits use them.
//! * `FlowDef` has public fields so hosts and fakes can build one; a definition that did
//!   not come from [`parse_flow`] should be checked with [`validate`], and stores
//!   should re-parse stored bytes rather than trust a value.
//!
//! # Readings chosen in the language evaluators ([`lang`])
//!
//! * The condition evaluator gives the same results as the label-pack include evaluator
//!   on the shared vector file (`tests/corpus/conditions.json`, 627 vectors): a value or an
//!   operand of the wrong kind is an error, not a silent false (an earlier draft said
//!   false with a warning; the shared rule is stricter and an error stops the step);
//!   an empty string counts as empty, like null and a missing path (`exists` is false);
//!   `all` and `any` evaluate every child and an error in any child is the result.
//! * The flow format is stricter than the pack grammar in one place: `starts_with` and
//!   `ends_with` need a string operand in a file. The evaluator still returns the shared
//!   result on a hand-built tree.
//! * `contains` also accepts an array value and a scalar (membership; an element of another
//!   kind is not equal); the pack grammar has no arrays.
//! * Decimals are compared exactly by a small comparator in this crate (no `rust_decimal`
//!   dependency). A decimal written as a string is text, not a number.
//! * Interpolation: a null counts as missing (`??` applies); an empty string is a value.
//!   A value is never expanded twice. A step may resolve at most 256 KiB of strings in
//!   total (an addition: the design caps one string at 64 KiB).
//! * Request addresses: values (and `??` defaults) are percent-encoded as one segment or
//!   one query value, then the path rules run again on the final text. A value that
//!   would give an empty segment, a `.` or `..` segment, an encoded slash, a double
//!   encoding (`%`), or contains a control or direction-control character is refused
//!   (`Policy`) rather than passed on, because some servers decode `%2f` before they
//!   resolve dots. The host's own address check still runs afterwards.
//! * Errors are fixed sentences; none repeats a path, a value, a default or a template.
//!   The debug form of a run context prints counts only.
//! * `trigger.source`, `trigger.topic`, `trigger.received_at` and `run.id`, `run.flow`,
//!   `run.started_at`, `run.mode` are readable; any other `trigger` or `run` path reads
//!   nothing. A decimal path segment indexes an array only without a leading zero.
//!
//! # Readings chosen in the host traits ([`ports`])
//!
//! The stricter reading in each case; the module documentation lists the rules every trait
//! follows (defaults that fail closed, fixed-sentence errors, transient is not terminal,
//! limits before allocation, secrets never stored or serialised).
//!
//! * A claim and an applied version are **kept** when a run fails; `finish_run` never
//!   releases them. Two lines of the design disagree; keeping them means a redelivery
//!   cannot print twice.
//! * A business key with a stored version and an event without one, a stored version
//!   unknown and an event with one, or an equal version, give `Stale`.
//! * `EventVersion` is a non-negative integer. A host that reads the payload sets it; when
//!   it does not, the engine reads the flow's `version_key`: an integer, or a strict RFC 3339
//!   string in UTC whole seconds (fraction cut off, offset applied, a last path segment ending
//!   in `_gmt` may come without an offset). A string that is not such a time is refused with
//!   `bad_value` before anything is claimed, as is a string more than [`MAX_FUTURE_VERSION_SECS`]
//!   ahead of the engine clock. See [`parse_rfc3339_secs`].
//! * `RunFailure` carries a code only and its sentence is fixed; `ActionError::message` is
//!   a `&'static str`. A value cannot be put in either.
//! * A secret shorter than 6 or longer than 4096 bytes is refused when the `SecretValue`
//!   is made, not only by the consumers.
//! * `PrintRequest` starts with `untrusted_values` and `start_pending` both true.
//! * A stored flow is left disabled after every `put_revision`, a revision must be greater
//!   than the stored one, and a hand-built definition is checked again (it must parse back
//!   from its canonical form).
//! * The fake print port compares the whole request to tell a retry from a different
//!   request; the real port compares a plan digest that holds no secret value.
//! * `SystemRng` is seeded by the standard library's random keys, which is enough for
//!   backoff jitter and is not for secrets.
//!
//! Executor parameter checks (`param_*` codes) and `validate_bound` arrive with the packages
//! that own them. The in-memory run store does not model the delivery row handoff of the
//! claim transaction; `ManualSource` and the delivery store are not here. Run history with
//! redaction is [`history`], recovery and retention are on the engine, and the schedule
//! trigger is [`ScheduleSource`].
//!
//! # Example
//!
//! ```
//! use reyin_flow::{canonical_bytes, definition_hash, hex, parse_flow};
//!
//! let file = br#"{
//!   "format": "reyin-flow", "format_version": 1, "id": "hello",
//!   "name": "Hello", "revision": 1,
//!   "trigger": { "kind": "manual" },
//!   "steps": [ { "id": "s1", "kind": "set_variable",
//!     "params": { "name": "greeting", "value": "Hello {{trigger.payload.name}}" } } ]
//! }"#;
//! let def = parse_flow(file).expect("a valid flow");
//! assert_eq!(def.steps.len(), 1);
//! assert_eq!(hex(&definition_hash(&def)).len(), 64);
//! assert!(canonical_bytes(&def).starts_with(b"{\"format\":\"reyin-flow\""));
//!
//! // Anything else is refused with stable codes and pointers, never with the content.
//! let issues = parse_flow(br#"{"format": "other"}"#).unwrap_err();
//! assert_eq!(issues[0].code.as_str(), "wrong_format");
//! ```
#![forbid(unsafe_code)]

mod canonical;
pub mod engine;
mod error;
pub mod history;
mod host;
mod ids;
mod json;
pub mod lang;
pub mod limits;
mod model;
mod parse;
mod path;
pub mod placeholder;
mod pointer;
pub mod ports;
mod rename;
mod rfc3339;
mod schedule;
mod secrets;
mod summary;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
mod trace;
mod validate;

pub use canonical::{canonical_bytes, content_hash, definition_hash, hex};
pub use engine::{AwaitHold, AwaitingInfo};
pub use error::{FlowError, FlowIssue, IssueCode, Severity};
pub use host::{HostAliases, validate_against_host};
pub use ids::{Alias, ConnectionKind, FlowId, StepId, VarName};
pub use model::{
    ActionKind, ActionSpec, CmpOp, Condition, ConnectionRef, FlowDef, FlowLimits, HistoryPolicy,
    Jitter, Meta, OnError, Operand, Requires, RetrySpec, Scalar, StepDef, TriggerSpec, VarDecl,
};
pub use path::{Path, Root};
pub use ports::{
    ActionDefaults, ActionError, ActionErrorCode, ActionExecutor, ActionOutput, Actor, AttemptInfo,
    AttemptOutcome, AuditEvent, AuditFilter, AuditKind, AuditLog, BatchKey, BatchRef, BatchState,
    BoxFuture, CancelSource, CancelToken, ClaimOutcome, Clock, Delivery, DeliveryOutcome,
    EventError, EventSource, EventVersion, FailureCode, FlowStore, IdemKey, Label, LedgerWindow,
    NewRun, ParamIssue, PrintError, PrintPlan, PrintPort, PrintReceipt, PrintRequest, PrintStatus,
    PruneCutoffs, PruneReport, Rng, RunContext, RunFailure, RunFilter, RunId, RunInfo, RunMode,
    RunState, RunStore, SecretError, SecretRef, SecretStore, SecretValue, SkipReason, StepContext,
    StepInfo, StepState, StoreError, StoredFlow, Subscription, SystemClock, SystemRng, Timestamp,
    TriggerEvent, TriggerKind, TriggerSink, TriggerSource,
};
pub use rename::{RenameError, rename_connections};
pub use rfc3339::{MAX_FUTURE_VERSION_SECS, parse_rfc3339_secs};
pub use schedule::{ScheduleSource, Tick, TickResult};
pub use summary::{
    CapabilitySummary, DestinationSummary, NotifySummary, OutboundField, PrintStepSummary,
    QR_CONTENT_NOTICE, RenamedConnection, TriggerSummary,
};
pub use validate::validate;

use error::Sink;
use pointer::Ptr;

/// A parsed and validated flow with its warnings.
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub struct ParsedFlow {
    /// The definition.
    pub def: FlowDef,
    /// Warnings (for example `unused_alias`, `no_print_cap`); never errors.
    pub warnings: Vec<FlowIssue>,
}

/// Parses and validates a flow file, keeping the warnings.
///
/// Order: size, empty, byte order mark, UTF-8, JSON syntax and its limits, control
/// characters, then format and version, then the schema, then cross references and
/// safety rules.
///
/// # Errors
///
/// Every error issue found (at most 100). Syntax-level problems stop at the first one.
pub fn parse_flow_checked(bytes: &[u8]) -> Result<ParsedFlow, Vec<FlowIssue>> {
    let value = json::read(bytes).map_err(|i| vec![*i])?;
    let mut sink = Sink::default();
    let Some(def) = parse::build(&value, &mut sink) else {
        if !sink.has_errors() {
            sink.add(IssueCode::Syntax, &Ptr::root());
        }
        return Err(sink.issues);
    };
    let issues = validate(&def);
    let (errors, warnings): (Vec<_>, Vec<_>) = issues.into_iter().partition(FlowIssue::is_error);
    if errors.is_empty() {
        Ok(ParsedFlow { def, warnings })
    } else {
        Err(errors)
    }
}

/// Parses and validates a flow file. The only entry point for untrusted bytes; a
/// returned definition has passed every rule of the file format.
///
/// # Errors
///
/// See [`parse_flow_checked`].
pub fn parse_flow(bytes: &[u8]) -> Result<FlowDef, Vec<FlowIssue>> {
    parse_flow_checked(bytes).map(|p| p.def)
}
