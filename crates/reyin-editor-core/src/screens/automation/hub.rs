//! The Automations hub area: the flow list, a flow's status, turning a flow on or
//! off, deleting a flow, the pause switch of all automation, and the connections' quarantine.
//!
//! This file holds the area's types, its trait [`HubApi`] and the in-memory implementation of
//! that trait for [`crate::screens::fakes::FakeAutomationApi`]. The real adapter lives in the
//! desktop host (`reyin-editor-ui`, `host/control/hub.rs`). The screen's state is in
//! [`super::model`].
//!
//! Rules (the same as every area):
//!
//! * Text from the daemon is a [`DisplayText`]. Where a name has to go back to the daemon
//!   unchanged (a flow's id, a connection's name) it travels in an opaque type
//!   ([`FlowId`], [`ConnectionName`]) that has no `Display` and prints as `..`: it is never shown.
//! * A failed call shows the fixed sentence of its [`ApiErrorKind`]. "Why" is decided by the
//!   adapter re-reading (a refused enable becomes the code [`CODE_NEEDS_APPROVAL`] when the flow
//!   is not approved); daemon text never reaches a screen.
//! * Run states and failure codes are matched to enums with a fixed sentence each; a code this
//!   version does not know becomes `Other` and is never shown.
//! * The two calls that need a person ([`HubApi::resume_automation`] and
//!   [`HubApi::release_connection`]) answer [`Outcome::Declined`] when the person said no in the
//!   native dialog, and send nothing then.

use super::super::api::{ApiError, ApiErrorKind, Cursor, Page, PageRequest};
use super::super::text::{DisplayText, display_text};
use async_trait::async_trait;
use std::sync::Mutex;

/// How many flow rows a page of the screen asks for (the daemon's cap is 100).
pub const FLOW_PAGE_ROWS: u32 = 25;
/// How many connection rows a page of the screen asks for.
pub const CONNECTION_PAGE_ROWS: u32 = 25;
/// The longest flow or connection name kept, in characters.
pub const NAME_CHARS: usize = 80;
/// The most triggers kept per flow (a flow has one today).
pub const MAX_TRIGGERS: usize = 4;
/// The longest topic, bind or reason text kept, in characters.
pub const TEXT_CHARS: usize = 120;
/// The longest warning of `hooks.status` kept, in characters.
pub const WARNING_CHARS: usize = 240;
/// The most warnings, connections and pollers kept from one `hooks.status` reply.
pub const MAX_STATUS_ROWS: usize = 100;

/// The code of an [`ApiError`] for "this flow has no approved revision". The adapter sets it
/// after re-reading the list, so the screen can say why without any daemon text.
pub const CODE_NEEDS_APPROVAL: &str = "needs_approval";

// ---- opaque names ------------------------------------------------------------------------------

macro_rules! opaque_name {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Clone, PartialEq, Eq, Hash)]
        pub struct $name(String);

        impl $name {
            /// Wrap a name the daemon returned.
            #[must_use]
            pub fn new(text: String) -> Self {
                Self(text)
            }

            /// The name, for the next request (host adapters only; never shown).
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl std::fmt::Debug for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(concat!(stringify!($name), "(..)"))
            }
        }
    };
}

opaque_name!(
    /// A flow's id (its slug). It goes back to the daemon exactly as it came, so it is not run
    /// through [`display_text`], and it has no `Display`: it is never shown.
    FlowId
);
opaque_name!(
    /// A connection's name as the daemon spells it. Never shown; the row's `name` is.
    ConnectionName
);

// ---- triggers ----------------------------------------------------------------------------------

/// What starts a flow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TriggerKind {
    /// A person presses Run.
    Manual,
    /// A shop or another system sends something to the listener.
    Webhook,
    /// Reyin asks a shop on a timer.
    Poll,
    /// A timer.
    Schedule,
    /// A kind this version does not know.
    Other,
}

impl TriggerKind {
    /// The kind for the daemon's word.
    #[must_use]
    pub fn parse(word: &str) -> Self {
        match word {
            "manual" => Self::Manual,
            "webhook" => Self::Webhook,
            "poll" => Self::Poll,
            "schedule" => Self::Schedule,
            _ => Self::Other,
        }
    }
}

/// One trigger of a flow, as `flow.list` gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TriggerSummary {
    /// What kind of trigger.
    pub kind: TriggerKind,
    /// The connection that feeds the flow, if any.
    pub connection: Option<DisplayText>,
    /// The topic or resource, if any.
    pub topic: Option<DisplayText>,
    /// The interval in seconds, if any.
    pub every_secs: Option<u32>,
    /// The reconcile interval in seconds, if any.
    pub reconcile_secs: Option<u32>,
}

/// "30 seconds", "15 minutes", "2 hours".
fn interval(secs: u32) -> String {
    let (n, unit) = if secs >= 3600 && secs.is_multiple_of(3600) {
        (secs / 3600, "hour")
    } else if secs >= 60 && secs.is_multiple_of(60) {
        (secs / 60, "minute")
    } else {
        (secs, "second")
    };
    format!("{n} {unit}{}", if n == 1 { "" } else { "s" })
}

impl TriggerSummary {
    /// The trigger in plain words: a fixed frame around the cleaned connection and topic.
    #[must_use]
    pub fn sentence(&self) -> DisplayText {
        let connection = self
            .connection
            .as_ref()
            .map_or("a connection", |c| c.as_str());
        let every = self
            .every_secs
            .map_or("regularly".to_owned(), |s| format!("every {}", interval(s)));
        let mut text = match (self.kind, &self.topic) {
            (TriggerKind::Manual, _) => "When you press Run".to_owned(),
            (TriggerKind::Webhook, Some(topic)) => {
                format!("When \u{201C}{topic}\u{201D} arrives from {connection}")
            }
            (TriggerKind::Webhook, None) => format!("When something arrives from {connection}"),
            (TriggerKind::Poll, Some(topic)) => {
                format!("Checks {connection} for \u{201C}{topic}\u{201D} {every}")
            }
            (TriggerKind::Poll, None) => format!("Checks {connection} {every}"),
            (TriggerKind::Schedule, _) => {
                let mut every = every;
                if let Some(first) = every.get_mut(..1) {
                    first.make_ascii_uppercase();
                }
                every
            }
            (TriggerKind::Other, _) => "A start this version does not describe".to_owned(),
        };
        if self.kind == TriggerKind::Webhook
            && let Some(secs) = self.reconcile_secs
        {
            text.push_str(&format!(", also checked every {}", interval(secs)));
        }
        display_text(&text, TEXT_CHARS * 2)
    }
}

// ---- runs --------------------------------------------------------------------------------------

/// The state of a run, as `flow.history` words it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunState {
    /// Waiting for a slot.
    Queued,
    /// Executing.
    Running,
    /// Waiting for a person (a print cap).
    AwaitingConfirmation,
    /// Finished well.
    Succeeded,
    /// Finished with a failure.
    Failed,
    /// Cancelled.
    Cancelled,
    /// Ran past the run timeout.
    TimedOut,
    /// Found running at start; waits for a decision.
    Interrupted,
    /// A state this version does not know.
    Unknown,
}

impl RunState {
    /// The state for the daemon's word.
    #[must_use]
    pub fn parse(word: &str) -> Self {
        match word {
            "queued" => Self::Queued,
            "running" => Self::Running,
            "awaiting_confirmation" => Self::AwaitingConfirmation,
            "succeeded" => Self::Succeeded,
            "failed" => Self::Failed,
            "cancelled" => Self::Cancelled,
            "timed_out" => Self::TimedOut,
            "interrupted" => Self::Interrupted,
            _ => Self::Unknown,
        }
    }

    /// The word shown for the state.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Queued => "Waiting to start",
            Self::Running => "Running",
            Self::AwaitingConfirmation => "Waiting for you",
            Self::Succeeded => "Succeeded",
            Self::Failed => "Failed",
            Self::Cancelled => "Cancelled",
            Self::TimedOut => "Took too long",
            Self::Interrupted => "Interrupted",
            Self::Unknown => "Unknown",
        }
    }

    /// Whether the run ended badly.
    #[must_use]
    pub const fn is_bad(self) -> bool {
        matches!(self, Self::Failed | Self::TimedOut | Self::Interrupted)
    }
}

/// Why a run failed: the daemon's failure code matched to a fixed sentence. A code that is not
/// in the table is [`RunProblem::Other`]; its text is never shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunProblem {
    /// `step_failed`.
    StepFailed,
    /// `timeout`.
    Timeout,
    /// `unsafe_driver`.
    UnsafeDriver,
    /// `output_too_large`.
    OutputTooLarge,
    /// `missing_value`.
    MissingValue,
    /// `cancelled`.
    Cancelled,
    /// `internal`.
    Internal,
    /// `raw_element_refused`.
    RawElementRefused,
    /// `print_count_unknown`.
    PrintCountUnknown,
    /// `field_not_exportable`.
    FieldNotExportable,
    /// `decision_expired`.
    DecisionExpired,
    /// `print_disabled`.
    PrintDisabled,
    /// A code this version does not know.
    Other,
}

impl RunProblem {
    /// Every problem, for tests.
    pub const ALL: [Self; 13] = [
        Self::StepFailed,
        Self::Timeout,
        Self::UnsafeDriver,
        Self::OutputTooLarge,
        Self::MissingValue,
        Self::Cancelled,
        Self::Internal,
        Self::RawElementRefused,
        Self::PrintCountUnknown,
        Self::FieldNotExportable,
        Self::DecisionExpired,
        Self::PrintDisabled,
        Self::Other,
    ];

    /// The problem for the daemon's failure code (`error_code` of `flow.history`).
    #[must_use]
    pub fn from_code(code: &str) -> Self {
        match code {
            "step_failed" => Self::StepFailed,
            "timeout" => Self::Timeout,
            "unsafe_driver" => Self::UnsafeDriver,
            "output_too_large" => Self::OutputTooLarge,
            "missing_value" => Self::MissingValue,
            "cancelled" => Self::Cancelled,
            "internal" => Self::Internal,
            "raw_element_refused" => Self::RawElementRefused,
            "print_count_unknown" => Self::PrintCountUnknown,
            "field_not_exportable" => Self::FieldNotExportable,
            "decision_expired" => Self::DecisionExpired,
            "print_disabled" => Self::PrintDisabled,
            _ => Self::Other,
        }
    }

    /// The sentence for the problem: plain words, a cause and what it means.
    #[must_use]
    pub const fn sentence(self) -> &'static str {
        match self {
            Self::StepFailed => "A step of the last run failed, so it stopped.",
            Self::Timeout => "The last run took too long and was stopped.",
            Self::UnsafeDriver => {
                "The last run was stopped: this printer cannot print unattended data safely."
            }
            Self::OutputTooLarge => "The last run was stopped: a step produced too much data.",
            Self::MissingValue => {
                "The last run was stopped: the incoming data lacked a value the flow needs."
            }
            Self::Cancelled => "The last run was cancelled.",
            Self::Internal => "The last run stopped because of a problem inside Reyin.",
            Self::RawElementRefused => {
                "The last run was stopped: the label design holds a raw printer command, which automation does not print."
            }
            Self::PrintCountUnknown => {
                "The last run was stopped: Reyin could not count the labels it would print."
            }
            Self::FieldNotExportable => {
                "The last run was stopped: a field is not allowed to leave this computer."
            }
            Self::DecisionExpired => "An interrupted run was not decided in time and was ended.",
            Self::PrintDisabled => {
                "The last run was stopped: printing from flows is off. Turn on [batch] enabled in the daemon configuration."
            }
            Self::Other => "The last run failed.",
        }
    }
}

/// The last run of a flow in short.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunBrief {
    /// Its state.
    pub state: RunState,
    /// Why it failed, when it did.
    pub problem: Option<RunProblem>,
    /// Unix seconds it started, if it did.
    pub started_at: Option<u64>,
    /// Unix seconds it ended, if it did.
    pub ended_at: Option<u64>,
}

impl RunBrief {
    /// The sentence for a bad run: the table sentence for its code, or one for its state.
    #[must_use]
    pub fn problem_sentence(&self) -> &'static str {
        match (self.problem, self.state) {
            (Some(problem), _) => problem.sentence(),
            (None, RunState::TimedOut) => RunProblem::Timeout.sentence(),
            (None, RunState::Interrupted) => {
                "The last run was interrupted and waits for a decision."
            }
            (None, _) => RunProblem::Other.sentence(),
        }
    }
}

/// What is known of a flow's last run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LastRun {
    /// Not asked yet, or the ask stopped before this row.
    NotRead,
    /// The flow has never run.
    Never,
    /// The last run.
    Ran(RunBrief),
}

// ---- the flow list -----------------------------------------------------------------------------

/// Whether a flow is stored with an approved revision or only held after an import.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlowState {
    /// A stored revision (`active_revision`).
    ActiveRevision,
    /// Held until approved (`imported_inactive`).
    ImportedInactive,
}

/// The chip of a flow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlowStatus {
    /// Enabled and nothing is wrong.
    On,
    /// Switched off.
    Off,
    /// Enabled, but its last run went wrong.
    NeedsAttention,
    /// A run waits for a person.
    AwaitingConfirmation,
    /// Not approved yet; it stays off until it is.
    ImportedOff,
}

impl FlowStatus {
    /// The chip text.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::On => "On",
            Self::Off => "Off",
            Self::NeedsAttention => "Needs attention",
            Self::AwaitingConfirmation => "Awaiting confirmation",
            Self::ImportedOff => "Imported and off",
        }
    }

    /// The chip's class suffix (a fixed word; CSS colours it with tokens).
    #[must_use]
    pub const fn tone(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Off => "off",
            Self::NeedsAttention => "attention",
            Self::AwaitingConfirmation => "waiting",
            Self::ImportedOff => "imported",
        }
    }
}

/// One flow of the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowRow {
    /// The flow's id, for the next call.
    pub id: FlowId,
    /// The flow's name.
    pub name: DisplayText,
    /// The stored revision number.
    pub revision: u32,
    /// Whether the flow is switched on.
    pub enabled: bool,
    /// Whether the revision is approved.
    pub approved: bool,
    /// Whether a changed revision is held for approval.
    pub held: bool,
    /// Stored or held.
    pub state: FlowState,
    /// Unix seconds of the last revision or enable change (0 when unknown).
    pub updated_at: u64,
    /// What starts the flow.
    pub triggers: Vec<TriggerSummary>,
    /// The last run, once read.
    pub last: LastRun,
}

impl FlowRow {
    /// A row with no trigger and nothing read, for tests and the fake.
    #[must_use]
    pub fn basic(id: &str, name: &str, enabled: bool) -> Self {
        Self {
            id: FlowId::new(id.to_owned()),
            name: display_text(name, NAME_CHARS),
            revision: 1,
            enabled,
            approved: true,
            held: false,
            state: FlowState::ActiveRevision,
            updated_at: 0,
            triggers: vec![TriggerSummary {
                kind: TriggerKind::Manual,
                connection: None,
                topic: None,
                every_secs: None,
                reconcile_secs: None,
            }],
            last: LastRun::NotRead,
        }
    }

    /// The chip. Not approved comes first (it cannot run at all), then a run waiting for a
    /// person, then a bad last run of an enabled flow.
    #[must_use]
    pub fn status(&self) -> FlowStatus {
        if self.state == FlowState::ImportedInactive || (!self.enabled && !self.approved) {
            return FlowStatus::ImportedOff;
        }
        match self.last {
            LastRun::Ran(run) if run.state == RunState::AwaitingConfirmation => {
                FlowStatus::AwaitingConfirmation
            }
            LastRun::Ran(run) if self.enabled && run.state.is_bad() => FlowStatus::NeedsAttention,
            _ if self.enabled => FlowStatus::On,
            _ => FlowStatus::Off,
        }
    }

    /// "Starts when": the first trigger in words.
    #[must_use]
    pub fn trigger_line(&self) -> DisplayText {
        self.triggers.first().map_or_else(
            || DisplayText::fixed_sentence("No start is set"),
            TriggerSummary::sentence,
        )
    }

    /// The one problem line: a fixed sentence, never daemon text. It comes from the chip, then
    /// from the last run's failure code through [`RunProblem`], then from a held revision.
    #[must_use]
    pub fn problem(&self) -> Option<&'static str> {
        match self.status() {
            FlowStatus::ImportedOff => Some("Not approved yet. It stays off until it is approved."),
            FlowStatus::AwaitingConfirmation => {
                Some("A run is waiting for your confirmation before it prints.")
            }
            FlowStatus::NeedsAttention => match self.last {
                LastRun::Ran(run) => Some(run.problem_sentence()),
                _ => None,
            },
            FlowStatus::On | FlowStatus::Off => match self.last {
                LastRun::Ran(run) if run.state.is_bad() => Some(run.problem_sentence()),
                _ if self.held => Some("A changed version is waiting for your approval."),
                _ => None,
            },
        }
    }

    /// The last run in words: "Succeeded, 2026-11-23 09:41 UTC", "Never run", or nothing while
    /// it has not been read.
    #[must_use]
    pub fn last_run_line(&self) -> Option<String> {
        match self.last {
            LastRun::NotRead => None,
            LastRun::Never => Some("Never run".to_owned()),
            LastRun::Ran(run) => Some(run.ended_at.or(run.started_at).map_or_else(
                || run.state.label().to_owned(),
                |at| format!("{}, {}", run.state.label(), format_utc(at)),
            )),
        }
    }
}

/// `2026-11-23 09:41 UTC` for Unix seconds (no time zone database here: the line says UTC).
#[must_use]
pub fn format_utc(secs: u64) -> String {
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let rest = secs % 86_400;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02} UTC",
        rest / 3600,
        rest % 3600 / 60
    )
}

// ---- connections and hooks status ---------------------------------------------------------------

/// One connection of `connection.list`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConnectionRow {
    /// The connection's name as the daemon spells it, for the next call.
    pub id: ConnectionName,
    /// The name to show.
    pub name: DisplayText,
    /// The preset (the kind of shop or service).
    pub preset: DisplayText,
    /// Whether a secret is stored (never its value).
    pub secret_present: bool,
    /// How many flows use the connection.
    pub flows: u32,
}

/// What the listener is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListenerState {
    /// Accepting deliveries.
    Listening,
    /// No listener runs (`hooks.status` answers "unavailable").
    NotRunning,
    /// A state this version does not know.
    Other,
}

impl ListenerState {
    /// The state for the daemon's word.
    #[must_use]
    pub fn parse(word: &str) -> Self {
        match word {
            "listening" => Self::Listening,
            _ => Self::Other,
        }
    }

    /// The words for the footer.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Listening => "Listening",
            Self::NotRunning => "Not running",
            Self::Other => "Unknown",
        }
    }
}

/// The listener block of `hooks.status`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listener {
    /// What it is doing.
    pub state: ListenerState,
    /// The daemon's word for a state this version does not know (`state` is then `Other`), for a
    /// "Details" line only. `None` for a state it knows.
    pub state_word: Option<DisplayText>,
    /// The address it listens on.
    pub bind: Option<DisplayText>,
    /// Whether it serves TLS 1.3.
    pub tls: bool,
    /// Unix seconds the certificate ends, if there is one.
    pub tls_not_after: Option<i64>,
    /// Whether the configuration allows a non-loopback bind.
    pub allow_non_loopback: bool,
}

/// The keys of the `rejected` object of `hooks.status`, as the daemon writes them: the variants of
/// `RejectClass` (`reyin-hooks`, `inbound/status.rs`) in snake case. A key not in this list is
/// counted under `other`. Pinned against the daemon's source by the test
/// `rejected_keys_are_the_daemons` (editor host) and against its output by `reyind`'s test
/// `hooks_status_rejected_keys_are_pinned`.
pub const REJECTED_KEYS: [&str; 10] = [
    "auth",
    "not_found",
    "method_not_allowed",
    "hygiene",
    "content_type",
    "body_too_large",
    "bad_request",
    "timeout",
    "rate_limited",
    "unavailable",
];

/// How many requests a connection turned away, by class (the daemon's `RejectClass`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rejected {
    /// 401: a wrong or missing signature, a time stamp out of range, an unknown connection, no
    /// secret or a missing event name. The daemon counts them as one class on purpose and keeps the
    /// cause in its own log, so the editor cannot tell them apart.
    pub auth: u64,
    /// 404: an address outside the grammar.
    pub not_found: u64,
    /// 405: a method other than POST.
    pub method_not_allowed: u64,
    /// 403: sent from a web page, or to a host name that is not allowed.
    pub hygiene: u64,
    /// 415: a content type that is not accepted.
    pub content_type: u64,
    /// 413: a body over the size limit.
    pub body_too_large: u64,
    /// 400 or 431: a request that could not be read.
    pub bad_request: u64,
    /// 408: too slow.
    pub timeout: u64,
    /// 429: too many in a short time.
    pub rate_limited: u64,
    /// 503: the service could not take it (store failure, full queue, shutting down).
    pub unavailable: u64,
    /// A class this version does not know.
    pub other: u64,
}

impl Rejected {
    /// The count of the class named `key` (a member of [`REJECTED_KEYS`]), or the slot of a class
    /// this version does not know.
    pub fn slot(&mut self, key: &str) -> &mut u64 {
        match key {
            "auth" => &mut self.auth,
            "not_found" => &mut self.not_found,
            "method_not_allowed" => &mut self.method_not_allowed,
            "hygiene" => &mut self.hygiene,
            "content_type" => &mut self.content_type,
            "body_too_large" => &mut self.body_too_large,
            "bad_request" => &mut self.bad_request,
            "timeout" => &mut self.timeout,
            "rate_limited" => &mut self.rate_limited,
            "unavailable" => &mut self.unavailable,
            _ => &mut self.other,
        }
    }

    /// The sum of every class.
    #[must_use]
    pub fn total(&self) -> u64 {
        [
            self.auth,
            self.not_found,
            self.method_not_allowed,
            self.hygiene,
            self.content_type,
            self.body_too_large,
            self.bad_request,
            self.timeout,
            self.rate_limited,
            self.unavailable,
            self.other,
        ]
        .into_iter()
        .fold(0, u64::saturating_add)
    }
}

/// A poller's role.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PollerRole {
    /// Asks the shop for new orders.
    Poll,
    /// Checks for orders a webhook missed.
    Reconcile,
    /// A role this version does not know.
    Other,
}

/// A poller's state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PollerState {
    /// Waiting for the next time.
    Idle,
    /// Backing off after failures.
    Backoff,
    /// Stopped by a rejected credential.
    Paused,
    /// Not running (see the reason).
    NotRunning,
    /// A state this version does not know.
    Other,
}

/// Why a poller is not running.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotRunningReason {
    /// All automation is paused.
    EnginePaused,
    /// Two flows want the same topic.
    TopicCollision,
    /// The connection is quarantined.
    Quarantined,
    /// The shop resource is not supported.
    ResourceNotSupported,
    /// The connection cannot poll.
    NotConfigured,
    /// The connection's secret is missing.
    SecretMissing,
    /// The poller's settings are not valid.
    Invalid,
    /// A reason this version does not know.
    Other,
}

impl NotRunningReason {
    /// The reason for the daemon's word.
    #[must_use]
    pub fn parse(word: &str) -> Self {
        match word {
            "engine_paused" => Self::EnginePaused,
            "topic_collision" => Self::TopicCollision,
            "quarantined" => Self::Quarantined,
            "resource_not_supported" => Self::ResourceNotSupported,
            "not_configured" => Self::NotConfigured,
            "secret_missing" => Self::SecretMissing,
            "invalid" => Self::Invalid,
            _ => Self::Other,
        }
    }
}

/// One poller of a connection, from `hooks.status` `polling`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PollerRow {
    /// The topic or resource it works on.
    pub topic: DisplayText,
    /// Its role.
    pub role: PollerRole,
    /// Its interval in seconds, when it runs.
    pub every_secs: Option<u32>,
    /// Its state.
    pub state: PollerState,
    /// Why it does not run, when it does not.
    pub reason: Option<NotRunningReason>,
    /// Failures in a row.
    pub consecutive_failures: u32,
    /// The class name of its last error, if any.
    pub last_error: Option<DisplayText>,
    /// Unix seconds of its last success.
    pub last_success_at: Option<u64>,
    /// How many runs it cut short.
    pub truncated_runs: u64,
    /// How many runs it slowed down.
    pub throttled_runs: u64,
}

/// Which secret a polling connection uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Credential {
    /// Its own.
    Separate,
    /// The webhook secret.
    Shared,
}

/// One connection of `hooks.status`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HooksConnection {
    /// The connection's name as the daemon spells it.
    pub id: ConnectionName,
    /// The name to show.
    pub name: DisplayText,
    /// Unix seconds of the last verified delivery.
    pub last_verified_at: Option<u64>,
    /// Deliveries accepted.
    pub accepted: u64,
    /// Deliveries seen twice.
    pub duplicate: u64,
    /// Deliveries turned away.
    pub rejected: Rejected,
    /// Whether the secret resolves.
    pub secret_ok: bool,
    /// Recorded deliveries not yet handed to a flow (at most the daemon's scan cap).
    pub queue_depth: u64,
    /// The daemon's scan stopped at its cap, so `queue_depth` is a lower bound ("N or more").
    /// `false` when an older daemon leaves the member out.
    pub queue_depth_capped: bool,
    /// Recorded deliveries that will expire soon.
    pub expiring_soon: u64,
    /// The last clock difference in milliseconds, if known.
    pub clock_skew_ms: Option<i64>,
    /// Its pollers.
    pub polling: Vec<PollerRow>,
    /// Which secret it polls with, if it polls.
    pub credential: Option<Credential>,
}

/// `hooks.status`, the whole reply parsed once. The endpoints screen renders more of it than the hub does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HooksStatus {
    /// The listener.
    pub listener: Listener,
    /// TLS handshakes that failed.
    pub tls_handshake_failures: u64,
    /// Deliveries near the end of their retention.
    pub held_expiring: u64,
    /// How long before expiry a delivery counts as expiring, in seconds.
    pub expiring_window_secs: u64,
    /// Each connection.
    pub connections: Vec<HooksConnection>,
    /// Warnings the daemon wrote (no secrets).
    pub warnings: Vec<DisplayText>,
}

impl HooksStatus {
    /// The status of a daemon with no listener (`hooks.status` is "unavailable").
    #[must_use]
    pub fn listener_off() -> Self {
        Self {
            listener: Listener {
                state: ListenerState::NotRunning,
                state_word: None,
                bind: None,
                tls: false,
                tls_not_after: None,
                allow_non_loopback: false,
            },
            tls_handshake_failures: 0,
            held_expiring: 0,
            expiring_window_secs: 0,
            connections: Vec::new(),
            warnings: Vec::new(),
        }
    }

    /// Whether a poller says all automation is paused: the one place the pause state shows.
    #[must_use]
    pub fn engine_paused(&self) -> bool {
        self.connections.iter().any(|c| {
            c.polling
                .iter()
                .any(|p| p.reason == Some(NotRunningReason::EnginePaused))
        })
    }

    /// All rejected deliveries of every connection.
    #[must_use]
    pub fn rejected_total(&self) -> u64 {
        self.connections
            .iter()
            .fold(0, |sum, c| sum.saturating_add(c.rejected.total()))
    }

    /// The latest verified delivery of any connection (Unix seconds).
    #[must_use]
    pub fn last_verified_at(&self) -> Option<u64> {
        self.connections
            .iter()
            .filter_map(|c| c.last_verified_at)
            .max()
    }

    /// The recorded deliveries, not yet handed to a flow, of `name` (`None` when the status does not list it).
    #[must_use]
    pub fn queue_depth(&self, name: &ConnectionName) -> Option<u64> {
        self.connections
            .iter()
            .find(|c| &c.id == name)
            .map(|c| c.queue_depth)
    }

    /// Whether the pending count of `name` is a lower bound because the daemon's scan stopped at
    /// its cap (`false` when the status does not list it or does not say).
    #[must_use]
    pub fn queue_depth_capped(&self, name: &ConnectionName) -> bool {
        self.connections
            .iter()
            .find(|c| &c.id == name)
            .is_some_and(|c| c.queue_depth_capped)
    }
}

// ---- the API -----------------------------------------------------------------------------------

/// How a call that needs a person ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The call went through.
    Done,
    /// The person said no in the dialog; nothing was sent.
    Declined,
}

/// The hub's calls on the daemon's control API.
#[async_trait(?Send)]
pub trait HubApi {
    /// `flow.list`: one page. The page holds at most the request's limit.
    async fn list_flows(
        &self,
        page: PageRequest,
        after: Option<Cursor>,
    ) -> Result<Page<FlowRow>, ApiError>;

    /// `flow.history` with a limit of 1: the flow's last run (`None`: it never ran).
    async fn last_run(&self, flow: &FlowId) -> Result<Option<RunBrief>, ApiError>;

    /// `flow.set_enabled`. A refusal because the flow is not approved comes back as an error
    /// with the code [`CODE_NEEDS_APPROVAL`].
    async fn set_flow_enabled(&self, flow: &FlowId, enabled: bool) -> Result<(), ApiError>;

    /// `flow.delete`: removes the flow and keeps its run history.
    async fn delete_flow(&self, flow: &FlowId) -> Result<(), ApiError>;

    /// `hooks.status`, parsed whole. A daemon with no listener answers `Ok` with
    /// [`HooksStatus::listener_off`].
    async fn hooks_status(&self) -> Result<HooksStatus, ApiError>;

    /// `automation.status`, the `paused` answer: whether the kill switch is on. A daemon that has
    /// no such read answers an error, and the screen falls back to what `hooks.status` shows.
    async fn automation_paused(&self) -> Result<bool, ApiError>;

    /// `automation.pause`: stop all automation. No confirmation (pausing only stops things).
    async fn pause_automation(&self) -> Result<(), ApiError>;

    /// `automation.resume`: start automation again, after a native confirmation.
    async fn resume_automation(&self) -> Result<Outcome, ApiError>;

    /// `connection.list`: one page.
    async fn list_connections(
        &self,
        page: PageRequest,
        after: Option<Cursor>,
    ) -> Result<Page<ConnectionRow>, ApiError>;

    /// `connection.get`, the `quarantined` answer.
    async fn connection_quarantined(&self, name: &ConnectionName) -> Result<bool, ApiError>;

    /// `connection.quarantine`: stop a connection's deliveries from starting runs. No
    /// confirmation.
    async fn quarantine_connection(&self, name: &ConnectionName) -> Result<(), ApiError>;

    /// `connection.release`: let a quarantined connection deliver again, after a native
    /// confirmation.
    async fn release_connection(&self, name: &ConnectionName) -> Result<Outcome, ApiError>;
}

// ---- the in-memory implementation ---------------------------------------------------------------

/// Which call the fake was asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HubCall {
    /// `list_flows`, with the page limit and whether a cursor came.
    ListFlows {
        /// The limit asked.
        limit: u32,
        /// Whether it continued a list.
        continued: bool,
    },
    /// `last_run`.
    LastRun,
    /// `set_flow_enabled`.
    SetEnabled(bool),
    /// `delete_flow`.
    DeleteFlow,
    /// `hooks_status`.
    HooksStatus,
    /// `automation_paused`.
    AutomationStatus,
    /// `pause_automation`.
    Pause,
    /// `resume_automation`.
    Resume,
    /// `list_connections`.
    ListConnections,
    /// `connection_quarantined`.
    ConnectionQuarantined,
    /// `quarantine_connection`.
    Quarantine,
    /// `release_connection`.
    Release,
}

/// What the fake answers. Set the fields you need; the rest answers like a quiet daemon.
#[derive(Clone, Debug)]
pub struct HubScript {
    /// The flows, in list order.
    pub flows: Vec<FlowRow>,
    /// The connections with their quarantine state, in list order.
    pub connections: Vec<(ConnectionRow, bool)>,
    /// The reply of `hooks_status`.
    pub hooks: Result<HooksStatus, ApiError>,
    /// A call that fails with this error whenever it is made.
    pub failing: Vec<(HubCallKind, ApiError)>,
    /// Whether the person declines the confirmation of resume and release.
    pub declines: bool,
    /// Whether all automation is paused (changed by pause and resume).
    pub paused: bool,
    /// Flows that cannot be enabled because they were never approved (as the daemon says).
    pub needs_approval: Vec<FlowId>,
    /// Whether `list_connections` yields to the executor once before it answers (a daemon that
    /// takes a moment), so a test can make two reads overlap.
    pub yields: bool,
}

/// The calls a [`HubScript`] can make fail, without their arguments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HubCallKind {
    /// `list_flows`.
    ListFlows,
    /// `last_run`.
    LastRun,
    /// `set_flow_enabled`.
    SetEnabled,
    /// `delete_flow`.
    DeleteFlow,
    /// `hooks_status`.
    HooksStatus,
    /// `automation_paused`.
    AutomationStatus,
    /// `pause_automation`.
    Pause,
    /// `resume_automation`.
    Resume,
    /// `list_connections`.
    ListConnections,
    /// `connection_quarantined`.
    ConnectionQuarantined,
    /// `quarantine_connection`.
    Quarantine,
    /// `release_connection`.
    Release,
}

impl HubCall {
    fn kind(self) -> HubCallKind {
        match self {
            Self::ListFlows { .. } => HubCallKind::ListFlows,
            Self::LastRun => HubCallKind::LastRun,
            Self::SetEnabled(_) => HubCallKind::SetEnabled,
            Self::DeleteFlow => HubCallKind::DeleteFlow,
            Self::HooksStatus => HubCallKind::HooksStatus,
            Self::AutomationStatus => HubCallKind::AutomationStatus,
            Self::Pause => HubCallKind::Pause,
            Self::Resume => HubCallKind::Resume,
            Self::ListConnections => HubCallKind::ListConnections,
            Self::ConnectionQuarantined => HubCallKind::ConnectionQuarantined,
            Self::Quarantine => HubCallKind::Quarantine,
            Self::Release => HubCallKind::Release,
        }
    }
}

impl Default for HubScript {
    fn default() -> Self {
        Self {
            flows: Vec::new(),
            connections: Vec::new(),
            hooks: Ok(HooksStatus::listener_off()),
            failing: Vec::new(),
            declines: false,
            paused: false,
            needs_approval: Vec::new(),
            yields: false,
        }
    }
}

/// The hub area of [`crate::screens::fakes::FakeAutomationApi`]: scripted replies and a call log.
#[derive(Default)]
pub struct HubFake {
    script: Mutex<HubScript>,
    calls: Mutex<Vec<HubCall>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl HubFake {
    /// Change the script.
    pub fn script(&self, change: impl FnOnce(&mut HubScript)) {
        change(&mut lock(&self.script));
    }

    /// The calls so far, oldest first.
    #[must_use]
    pub fn calls(&self) -> Vec<HubCall> {
        lock(&self.calls).clone()
    }

    /// Whether all automation is paused, as the fake daemon holds it.
    #[must_use]
    pub fn paused(&self) -> bool {
        lock(&self.script).paused
    }

    /// Log `call` and answer its scripted failure, if any.
    fn enter(&self, call: HubCall) -> Result<(), ApiError> {
        lock(&self.calls).push(call);
        let script = lock(&self.script);
        match script.failing.iter().find(|(kind, _)| *kind == call.kind()) {
            Some((_, error)) => Err(error.clone()),
            None => Ok(()),
        }
    }

    /// A page of `items` starting at the cursor (a decimal index), never longer than the limit.
    fn page<T: Clone>(items: &[T], page: PageRequest, after: Option<&Cursor>) -> Page<T> {
        let start = after
            .and_then(|c| c.as_str().parse::<usize>().ok())
            .unwrap_or(0)
            .min(items.len());
        let end = start.saturating_add(page.limit() as usize).min(items.len());
        let next = (end < items.len()).then(|| Cursor::new(end.to_string()));
        Page::new(
            items[start..end].to_vec(),
            page,
            next,
            Some(items.len() as u64),
        )
    }

    /// Add to the seeded `hooks.status` a connection named `hostile` whose poller and listener
    /// carry the corpus string `text` in every text field (the endpoints screen draws them).
    pub fn seed_hostile_hooks(&self, text: &str) {
        self.script(|s| {
            if let Ok(status) = &mut s.hooks {
                status.listener.state_word = Some(display_text(text, TEXT_CHARS));
                status.connections = vec![HooksConnection {
                    id: ConnectionName::new("hostile".to_owned()),
                    name: display_text(text, NAME_CHARS),
                    last_verified_at: Some(1_700_000_000),
                    accepted: 2,
                    duplicate: 1,
                    rejected: Rejected {
                        auth: 15,
                        rate_limited: 2,
                        ..Rejected::default()
                    },
                    secret_ok: true,
                    queue_depth: 1,
                    queue_depth_capped: false,
                    expiring_soon: 1,
                    clock_skew_ms: Some(540_000),
                    polling: vec![PollerRow {
                        topic: display_text(text, NAME_CHARS),
                        role: PollerRole::Reconcile,
                        every_secs: Some(900),
                        state: PollerState::Backoff,
                        reason: None,
                        consecutive_failures: 2,
                        last_error: Some(display_text(text, NAME_CHARS)),
                        last_success_at: Some(1_700_000_000),
                        truncated_runs: 0,
                        throttled_runs: 0,
                    }],
                    credential: Some(Credential::Shared),
                }];
            }
        });
    }

    /// Seed every text field with the corpus string `text` (for hostile-screen tests).
    pub fn seed_hostile(&self, text: &str) {
        self.script(|s| {
            let trigger = TriggerSummary {
                kind: TriggerKind::Webhook,
                connection: Some(display_text(text, NAME_CHARS)),
                topic: Some(display_text(text, NAME_CHARS)),
                every_secs: None,
                reconcile_secs: Some(300),
            };
            let mut flow = FlowRow::basic("hostile", text, true);
            flow.triggers = vec![trigger];
            s.flows = vec![flow];
            s.connections = vec![(
                ConnectionRow {
                    id: ConnectionName::new("hostile".to_owned()),
                    name: display_text(text, NAME_CHARS),
                    preset: display_text(text, NAME_CHARS),
                    secret_present: true,
                    flows: 1,
                },
                false,
            )];
            let mut status = HooksStatus::listener_off();
            status.listener.state = ListenerState::Listening;
            status.listener.bind = Some(display_text(text, TEXT_CHARS));
            status.warnings = vec![display_text(text, WARNING_CHARS)];
            s.hooks = Ok(status);
        });
    }
}

/// A future that is pending once and then ready: one turn of the executor.
#[derive(Default)]
struct YieldOnce(bool);

impl std::future::Future for YieldOnce {
    type Output = ();

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<()> {
        if self.0 {
            std::task::Poll::Ready(())
        } else {
            self.0 = true;
            cx.waker().wake_by_ref();
            std::task::Poll::Pending
        }
    }
}

/// The flow an id names, in a script.
fn flow_mut<'a>(script: &'a mut HubScript, id: &FlowId) -> Option<&'a mut FlowRow> {
    script.flows.iter_mut().find(|f| &f.id == id)
}

#[async_trait(?Send)]
impl HubApi for super::super::fakes::FakeAutomationApi {
    async fn list_flows(
        &self,
        page: PageRequest,
        after: Option<Cursor>,
    ) -> Result<Page<FlowRow>, ApiError> {
        let fake = &self.hub;
        fake.enter(HubCall::ListFlows {
            limit: page.limit(),
            continued: after.is_some(),
        })?;
        // `flow.list` does not carry the last run: rows come back unread, as from the daemon.
        let rows: Vec<FlowRow> = lock(&fake.script)
            .flows
            .iter()
            .cloned()
            .map(|mut row| {
                row.last = LastRun::NotRead;
                row
            })
            .collect();
        Ok(HubFake::page(&rows, page, after.as_ref()))
    }

    async fn last_run(&self, flow: &FlowId) -> Result<Option<RunBrief>, ApiError> {
        self.hub.enter(HubCall::LastRun)?;
        let script = lock(&self.hub.script);
        match script.flows.iter().find(|f| &f.id == flow) {
            None => Err(ApiError::new(ApiErrorKind::NotFound)),
            Some(row) => Ok(match row.last {
                LastRun::Ran(run) => Some(run),
                _ => None,
            }),
        }
    }

    async fn set_flow_enabled(&self, flow: &FlowId, enabled: bool) -> Result<(), ApiError> {
        self.hub.enter(HubCall::SetEnabled(enabled))?;
        let mut script = lock(&self.hub.script);
        if enabled && script.needs_approval.contains(flow) {
            return Err(ApiError::new(ApiErrorKind::Refused).with_code(CODE_NEEDS_APPROVAL));
        }
        match flow_mut(&mut script, flow) {
            Some(row) => {
                row.enabled = enabled;
                Ok(())
            }
            None => Err(ApiError::new(ApiErrorKind::NotFound)),
        }
    }

    async fn delete_flow(&self, flow: &FlowId) -> Result<(), ApiError> {
        self.hub.enter(HubCall::DeleteFlow)?;
        let mut script = lock(&self.hub.script);
        let before = script.flows.len();
        script.flows.retain(|f| &f.id != flow);
        if script.flows.len() == before {
            return Err(ApiError::new(ApiErrorKind::NotFound));
        }
        Ok(())
    }

    async fn hooks_status(&self) -> Result<HooksStatus, ApiError> {
        self.hub.enter(HubCall::HooksStatus)?;
        lock(&self.hub.script).hooks.clone()
    }

    async fn automation_paused(&self) -> Result<bool, ApiError> {
        self.hub.enter(HubCall::AutomationStatus)?;
        Ok(lock(&self.hub.script).paused)
    }

    async fn pause_automation(&self) -> Result<(), ApiError> {
        self.hub.enter(HubCall::Pause)?;
        lock(&self.hub.script).paused = true;
        Ok(())
    }

    async fn resume_automation(&self) -> Result<Outcome, ApiError> {
        self.hub.enter(HubCall::Resume)?;
        let mut script = lock(&self.hub.script);
        if script.declines {
            return Ok(Outcome::Declined);
        }
        script.paused = false;
        Ok(Outcome::Done)
    }

    async fn list_connections(
        &self,
        page: PageRequest,
        after: Option<Cursor>,
    ) -> Result<Page<ConnectionRow>, ApiError> {
        self.hub.enter(HubCall::ListConnections)?;
        if lock(&self.hub.script).yields {
            YieldOnce::default().await;
        }
        let rows: Vec<ConnectionRow> = lock(&self.hub.script)
            .connections
            .iter()
            .map(|(row, _)| row.clone())
            .collect();
        Ok(HubFake::page(&rows, page, after.as_ref()))
    }

    async fn connection_quarantined(&self, name: &ConnectionName) -> Result<bool, ApiError> {
        self.hub.enter(HubCall::ConnectionQuarantined)?;
        lock(&self.hub.script)
            .connections
            .iter()
            .find(|(row, _)| &row.id == name)
            .map(|(_, quarantined)| *quarantined)
            .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))
    }

    async fn quarantine_connection(&self, name: &ConnectionName) -> Result<(), ApiError> {
        self.hub.enter(HubCall::Quarantine)?;
        set_quarantine(&mut lock(&self.hub.script), name, true).map(|_| ())
    }

    async fn release_connection(&self, name: &ConnectionName) -> Result<Outcome, ApiError> {
        self.hub.enter(HubCall::Release)?;
        let mut script = lock(&self.hub.script);
        if script.declines {
            return Ok(Outcome::Declined);
        }
        set_quarantine(&mut script, name, false).map(|_| Outcome::Done)
    }
}

fn set_quarantine(
    script: &mut HubScript,
    name: &ConnectionName,
    quarantined: bool,
) -> Result<(), ApiError> {
    match script
        .connections
        .iter_mut()
        .find(|(row, _)| &row.id == name)
    {
        Some((_, state)) => {
            *state = quarantined;
            Ok(())
        }
        None => Err(ApiError::new(ApiErrorKind::NotFound)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_daemon_run_state_is_known_to_the_editor() {
        // A state the daemon can report is a state the editor reads. `RunState::ALL` is
        // the daemon's list (a new variant stops its own crate from compiling until listed there).
        for state in reyin_flow::RunState::ALL {
            let debug = format!("{state:?}");
            let mut word = String::new();
            for (at, c) in debug.chars().enumerate() {
                if c.is_ascii_uppercase() && at > 0 {
                    word.push('_');
                }
                word.push(c.to_ascii_lowercase());
            }
            assert_ne!(RunState::parse(&word), RunState::Unknown, "{word}");
        }
        assert_eq!(RunState::parse("some_future_state"), RunState::Unknown);
    }

    use crate::screens::api::CONTROL_LIST_CAP;
    use crate::screens::fakes::FakeAutomationApi;
    use std::future::Future;
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    /// Run a future that is ready at once (the fakes never wait).
    fn ready<F: Future>(future: F) -> F::Output {
        let mut future = pin!(future);
        match future
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        {
            Poll::Ready(value) => value,
            Poll::Pending => panic!("a fake never waits"),
        }
    }

    fn trigger(kind: TriggerKind) -> TriggerSummary {
        TriggerSummary {
            kind,
            connection: Some(display_text("harbor-shop", 80)),
            topic: Some(display_text("orders/paid", 80)),
            every_secs: Some(900),
            reconcile_secs: None,
        }
    }

    #[test]
    fn trigger_sentences_for_the_four_kinds() {
        assert_eq!(
            trigger(TriggerKind::Manual).sentence().as_str(),
            "When you press Run"
        );
        assert_eq!(
            trigger(TriggerKind::Webhook).sentence().as_str(),
            "When \u{201C}orders/paid\u{201D} arrives from harbor-shop"
        );
        assert_eq!(
            trigger(TriggerKind::Poll).sentence().as_str(),
            "Checks harbor-shop for \u{201C}orders/paid\u{201D} every 15 minutes"
        );
        assert_eq!(
            trigger(TriggerKind::Schedule).sentence().as_str(),
            "Every 15 minutes"
        );
        // A webhook with a reconcile interval says so; an unknown kind and a missing part have
        // a fixed fallback; the intervals read as words.
        let mut webhook = trigger(TriggerKind::Webhook);
        webhook.reconcile_secs = Some(3600);
        assert!(
            webhook
                .sentence()
                .as_str()
                .ends_with(", also checked every 1 hour")
        );
        assert_eq!(
            trigger(TriggerKind::Other).sentence().as_str(),
            "A start this version does not describe"
        );
        let mut bare = trigger(TriggerKind::Schedule);
        bare.every_secs = Some(30);
        assert_eq!(bare.sentence().as_str(), "Every 30 seconds");
        bare.every_secs = None;
        assert_eq!(bare.sentence().as_str(), "Regularly");
        assert_eq!(TriggerKind::parse("poll"), TriggerKind::Poll);
        assert_eq!(TriggerKind::parse("<script>"), TriggerKind::Other);
    }

    fn row(enabled: bool, approved: bool, state: FlowState, last: LastRun) -> FlowRow {
        let mut row = FlowRow::basic("f", "Flow", enabled);
        row.approved = approved;
        row.state = state;
        row.last = last;
        row
    }

    fn ran(state: RunState) -> LastRun {
        LastRun::Ran(RunBrief {
            state,
            problem: Some(RunProblem::StepFailed),
            started_at: Some(1_700_000_000),
            ended_at: Some(1_700_000_060),
        })
    }

    #[test]
    fn flow_status_chip_per_state() {
        use FlowState::{ActiveRevision, ImportedInactive};
        let cases = [
            (
                row(true, true, ActiveRevision, LastRun::NotRead),
                FlowStatus::On,
            ),
            (
                row(true, true, ActiveRevision, ran(RunState::Succeeded)),
                FlowStatus::On,
            ),
            (
                row(false, true, ActiveRevision, LastRun::Never),
                FlowStatus::Off,
            ),
            (
                row(true, true, ActiveRevision, ran(RunState::Failed)),
                FlowStatus::NeedsAttention,
            ),
            (
                row(true, true, ActiveRevision, ran(RunState::TimedOut)),
                FlowStatus::NeedsAttention,
            ),
            (
                row(true, true, ActiveRevision, ran(RunState::Interrupted)),
                FlowStatus::NeedsAttention,
            ),
            (
                row(
                    true,
                    true,
                    ActiveRevision,
                    ran(RunState::AwaitingConfirmation),
                ),
                FlowStatus::AwaitingConfirmation,
            ),
            // A disabled flow whose last run failed is Off, not "needs attention".
            (
                row(false, true, ActiveRevision, ran(RunState::Failed)),
                FlowStatus::Off,
            ),
            (
                row(false, false, ImportedInactive, LastRun::Never),
                FlowStatus::ImportedOff,
            ),
            // Not approved wins over everything: it cannot run at all.
            (
                row(false, false, ActiveRevision, ran(RunState::Failed)),
                FlowStatus::ImportedOff,
            ),
        ];
        for (row, want) in cases {
            assert_eq!(row.status(), want, "{row:?}");
        }
        for status in [
            FlowStatus::On,
            FlowStatus::Off,
            FlowStatus::NeedsAttention,
            FlowStatus::AwaitingConfirmation,
            FlowStatus::ImportedOff,
        ] {
            assert!(!status.label().is_empty() && !status.tone().is_empty());
        }
    }

    #[test]
    fn row_problem_comes_from_a_fixed_table() {
        // Every daemon code has a sentence; a code that is not in the table gets the generic one,
        // and no sentence holds the text of the code.
        for code in [
            "step_failed",
            "timeout",
            "unsafe_driver",
            "output_too_large",
            "missing_value",
            "cancelled",
            "internal",
            "raw_element_refused",
            "print_count_unknown",
            "field_not_exportable",
            "decision_expired",
            "print_disabled",
        ] {
            assert_ne!(RunProblem::from_code(code), RunProblem::Other, "{code}");
        }
        for hostile in [
            "<img src=x onerror=alert(1)>",
            "",
            "STEP_FAILED",
            "step_failed\u{0}",
        ] {
            let problem = RunProblem::from_code(hostile);
            assert_eq!(problem, RunProblem::Other, "{hostile:?}");
            assert!(!problem.sentence().contains(hostile) || hostile.is_empty());
        }
        let mut sentences: Vec<&str> = RunProblem::ALL.iter().map(|p| p.sentence()).collect();
        let total = sentences.len();
        sentences.sort_unstable();
        sentences.dedup();
        assert_eq!(sentences.len(), total, "each problem has its own sentence");
        // The row's problem line follows the chip.
        let failed = row(true, true, FlowState::ActiveRevision, ran(RunState::Failed));
        assert_eq!(failed.problem(), Some(RunProblem::StepFailed.sentence()));
        let waiting = row(
            true,
            true,
            FlowState::ActiveRevision,
            ran(RunState::AwaitingConfirmation),
        );
        assert!(
            waiting
                .problem()
                .is_some_and(|p| p.contains("waiting for your confirmation"))
        );
        let imported = row(false, false, FlowState::ImportedInactive, LastRun::Never);
        assert!(
            imported
                .problem()
                .is_some_and(|p| p.starts_with("Not approved yet"))
        );
        let mut held = row(true, true, FlowState::ActiveRevision, LastRun::Never);
        held.held = true;
        assert!(
            held.problem()
                .is_some_and(|p| p.contains("changed version"))
        );
        assert_eq!(
            row(true, true, FlowState::ActiveRevision, LastRun::Never).problem(),
            None
        );
        // A timed-out run without a code still has its sentence.
        let timed_out = row(
            true,
            true,
            FlowState::ActiveRevision,
            LastRun::Ran(RunBrief {
                state: RunState::TimedOut,
                problem: None,
                started_at: None,
                ended_at: None,
            }),
        );
        assert_eq!(timed_out.problem(), Some(RunProblem::Timeout.sentence()));
    }

    #[test]
    fn the_last_run_reads_in_words_with_a_utc_time() {
        assert_eq!(format_utc(0), "1970-01-01 00:00 UTC");
        assert_eq!(format_utc(1_700_000_060), "2023-11-14 22:14 UTC");
        assert_eq!(format_utc(1_709_208_000), "2024-02-29 12:00 UTC");
        let r = row(true, true, FlowState::ActiveRevision, ran(RunState::Failed));
        assert_eq!(
            r.last_run_line().as_deref(),
            Some("Failed, 2023-11-14 22:14 UTC")
        );
        assert_eq!(
            row(true, true, FlowState::ActiveRevision, LastRun::NotRead).last_run_line(),
            None
        );
        assert_eq!(
            row(true, true, FlowState::ActiveRevision, LastRun::Never)
                .last_run_line()
                .as_deref(),
            Some("Never run")
        );
        assert_eq!(RunState::parse("timed_out"), RunState::TimedOut);
        assert_eq!(RunState::parse("<b>"), RunState::Unknown);
    }

    #[test]
    fn fake_hub_records_calls_and_scripts_replies() {
        let api = FakeAutomationApi::new();
        api.hub().script(|s| {
            s.flows = vec![
                FlowRow::basic("a", "A", false),
                FlowRow::basic("b", "B", true),
            ];
            s.connections = vec![(
                ConnectionRow {
                    id: ConnectionName::new("harbor".into()),
                    name: display_text("harbor", 80),
                    preset: display_text("shop", 80),
                    secret_present: true,
                    flows: 0,
                },
                false,
            )];
        });
        let a = FlowId::new("a".into());
        let page = ready(api.list_flows(PageRequest::control(25), None)).expect("page");
        assert_eq!(page.items().len(), 2);
        ready(api.set_flow_enabled(&a, true)).expect("enable");
        assert!(
            ready(api.list_flows(PageRequest::control(25), None))
                .expect("page")
                .items()[0]
                .enabled
        );
        // Pause and resume change what the fake daemon holds; a declined resume sends nothing.
        ready(api.pause_automation()).expect("pause");
        assert!(api.hub().paused());
        api.hub().script(|s| s.declines = true);
        assert_eq!(ready(api.resume_automation()), Ok(Outcome::Declined));
        assert!(api.hub().paused());
        api.hub().script(|s| s.declines = false);
        assert_eq!(ready(api.resume_automation()), Ok(Outcome::Done));
        assert!(!api.hub().paused());
        // Quarantine and release.
        let harbor = ConnectionName::new("harbor".into());
        assert_eq!(ready(api.connection_quarantined(&harbor)), Ok(false));
        ready(api.quarantine_connection(&harbor)).expect("quarantine");
        assert_eq!(ready(api.connection_quarantined(&harbor)), Ok(true));
        assert_eq!(ready(api.release_connection(&harbor)), Ok(Outcome::Done));
        // A scripted failure applies to its call only; an approval problem has its code.
        api.hub().script(|s| {
            s.failing = vec![(HubCallKind::DeleteFlow, ApiError::new(ApiErrorKind::Busy))];
            s.needs_approval = vec![FlowId::new("b".into())];
        });
        let b = FlowId::new("b".into());
        assert_eq!(
            ready(api.delete_flow(&a)).expect_err("scripted").kind,
            ApiErrorKind::Busy
        );
        let refused = ready(api.set_flow_enabled(&b, true)).expect_err("needs approval");
        assert_eq!(refused.code, Some(CODE_NEEDS_APPROVAL));
        assert_eq!(ready(api.hooks_status()), Ok(HooksStatus::listener_off()));
        let calls = api.hub().calls();
        assert_eq!(
            calls[0],
            HubCall::ListFlows {
                limit: 25,
                continued: false
            }
        );
        assert!(calls.contains(&HubCall::SetEnabled(true)) && calls.contains(&HubCall::Release));
        // The opaque names print as `..`.
        assert_eq!(format!("{a:?} {harbor:?}"), "FlowId(..) ConnectionName(..)");
    }

    #[test]
    fn flow_page_never_exceeds_the_cap() {
        let api = FakeAutomationApi::new();
        api.hub().script(|s| {
            s.flows = (0..250)
                .map(|i| FlowRow::basic(&format!("f{i}"), &format!("Flow {i}"), true))
                .collect();
        });
        let mut seen = 0;
        let mut after = None;
        let mut pages = 0;
        loop {
            let page =
                ready(api.list_flows(PageRequest::control(u32::MAX), after.take())).expect("page");
            assert!(page.items().len() <= CONTROL_LIST_CAP as usize);
            seen += page.items().len();
            pages += 1;
            match page.next {
                Some(next) => after = Some(next),
                None => break,
            }
        }
        assert_eq!((seen, pages), (250, 3));
        // The screen's own page is 25 rows.
        let page = ready(api.list_flows(PageRequest::control(FLOW_PAGE_ROWS), None)).expect("page");
        assert_eq!(page.items().len(), 25);
    }

    #[test]
    fn status_helpers_read_the_pause_state_and_the_counters() {
        let mut status = HooksStatus::listener_off();
        assert!(!status.engine_paused());
        let poller = PollerRow {
            topic: display_text("orders", 80),
            role: PollerRole::Poll,
            every_secs: None,
            state: PollerState::NotRunning,
            reason: Some(NotRunningReason::EnginePaused),
            consecutive_failures: 0,
            last_error: None,
            last_success_at: None,
            truncated_runs: 0,
            throttled_runs: 0,
        };
        status.connections = vec![HooksConnection {
            id: ConnectionName::new("harbor".into()),
            name: display_text("harbor", 80),
            last_verified_at: Some(10),
            accepted: 5,
            duplicate: 1,
            rejected: Rejected {
                auth: 2,
                body_too_large: 1,
                ..Rejected::default()
            },
            secret_ok: true,
            queue_depth: 4,
            queue_depth_capped: false,
            expiring_soon: 0,
            clock_skew_ms: None,
            polling: vec![poller],
            credential: Some(Credential::Shared),
        }];
        assert!(status.engine_paused());
        assert_eq!(status.rejected_total(), 3);
        assert_eq!(status.last_verified_at(), Some(10));
        assert_eq!(
            status.queue_depth(&ConnectionName::new("harbor".into())),
            Some(4)
        );
        assert_eq!(
            status.queue_depth(&ConnectionName::new("other".into())),
            None
        );
        assert_eq!(
            NotRunningReason::parse("engine_paused"),
            NotRunningReason::EnginePaused
        );
        assert_eq!(NotRunningReason::parse("x"), NotRunningReason::Other);
        assert_eq!(ListenerState::parse("listening"), ListenerState::Listening);
        assert_eq!(ListenerState::parse("<x>"), ListenerState::Other);
    }
}
