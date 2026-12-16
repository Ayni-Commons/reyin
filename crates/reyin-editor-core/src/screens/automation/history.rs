//! The Run history area: [`HistoryApi`], what crosses it, and its in-memory
//! implementation for [`crate::screens::fakes::FakeAutomationApi`]. The real adapter is in the
//! desktop host (`reyin-editor-ui`, `host/control/history.rs`); the screen's state is in
//! [`super::history_model`].
//!
//! Three reads and one call that changes state:
//!
//! * [`HistoryApi::flow_history`] (`flow.history`): the runs of one flow, newest first, paged.
//! * [`HistoryApi::run_detail`] and [`HistoryApi::watch_run`] (`flow.run_status`): the steps, the
//!   batches and, while a run waits for a person, what it waits for. `watch_run` carries the change
//!   counter of the last answer, so an unchanged run costs one short reply.
//! * [`HistoryApi::dry_run`] (`flow.run`, **always** with `mode: dry`): starts a run that prints and
//!   sends nothing. It is the only call here that changes anything, and it is listed in
//!   `UNCONFIRMED_MUTATIONS` of the host (BA-23). There is no live run: the call has no parameter
//!   that could make one.
//!
//! Rules:
//!
//! * Text from the service is a [`DisplayText`]: a step id, a batch id, a held step, an excerpt.
//!   A run id has no `Display` and goes back to the service unchanged ([`RunId`]).
//! * A state or a failure code is matched to an enum with a fixed sentence each. A word this
//!   version does not know is `Other`, shown with a generic sentence and never as the service's text.
//! * **No value of a run's data is here.** The service reports step ids, states, tries and codes,
//!   batch ids and states, and the count of labels of a waiting step. A run may also carry an
//!   *excerpt*: the redacted shape of the message that started it, with the values hidden except at
//!   the fields the flow keeps. The service always sends one (control API CA-12 says excerpts are off
//!   by default, but no such setting is built: recorded drift, BA-28), so the screen hides an empty
//!   one and shows any other as text, read only, under a title that says what it is.
//! * The sample a person types for a dry run is a [`SamplePayload`]. It is checked here (a JSON
//!   object, at most 16 KiB), never written to a log, and not in any `Debug` output; the screen
//!   drops it the moment it is sent.

use super::hub::{FlowId, RunProblem, RunState};
use crate::screens::api::{ApiError, ApiErrorKind, Cursor, Page, PageRequest};
use crate::screens::text::{DisplayText, display_text};
use async_trait::async_trait;
use std::sync::Mutex;

/// How many runs one page of the screen asks for (the daemon's cap is 100).
pub const RUN_PAGE_ROWS: u32 = 25;
/// The most runs `flow.history` lists for one flow: the service reads the newest 200 and pages inside
/// that window, so a flow with more runs shows exactly this many and no cursor. The screen says so
/// ([`crate::screens::automation::history_model::RUNS_WINDOW`]).
pub const SERVICE_RUN_WINDOW: usize = 200;
/// The most runs the screen keeps in memory for one flow, a bound for a service that lists more than
/// [`SERVICE_RUN_WINDOW`] (the real one cannot reach it).
pub const RUN_MEMORY_CAP: usize = 1_000;
/// The most steps kept from one run (a flow has at most 50; this is a bound, not a promise).
pub const MAX_STEPS: usize = 100;
/// The most batches kept from one run.
pub const MAX_BATCHES: usize = 100;
/// The longest run id kept, in characters.
pub const ID_CHARS: usize = 64;
/// The longest step id or batch id kept, in characters (a step id has at most 40).
pub const STEP_CHARS: usize = 64;
/// The longest excerpt kept, in characters (the service keeps at most 1 KiB).
pub const EXCERPT_CHARS: usize = 1_024;
/// The code of an [`ApiError`] for "this flow is switched off, so it cannot be dry run".
pub const CODE_FLOW_OFF: &str = "flow_off";

// ---- ids ---------------------------------------------------------------------------------------

/// A run's id. It goes back to the service exactly as it came, so it is not run through
/// [`display_text`], and it has no `Display`: it is never shown.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct RunId(String);

impl RunId {
    /// Wrap an id the service returned.
    #[must_use]
    pub fn new(text: String) -> Self {
        Self(text)
    }

    /// The id, for the next request (host adapters only; never shown).
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for RunId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("RunId(..)")
    }
}

// ---- one run of the list -----------------------------------------------------------------------

/// What started a run, as `flow.history` words it (`trigger_kind`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunTrigger {
    /// The service started it: a shop event, a schedule or a check of a shop.
    Event,
    /// A person started it.
    Manual,
    /// A word this version does not know.
    Other,
}

impl RunTrigger {
    /// The trigger for the service's word.
    #[must_use]
    pub fn parse(word: &str) -> Self {
        match word {
            "event" => Self::Event,
            "manual" => Self::Manual,
            _ => Self::Other,
        }
    }

    /// The short words of the "Started by" column.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Event => "By itself",
            Self::Manual => "By hand",
            Self::Other => "Not reported",
        }
    }
}

/// Whether a run was live or dry, as `flow.history` words it (`mode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunMode {
    /// A real run.
    Live,
    /// A dry run: nothing was printed or sent.
    Dry,
    /// The service does not say (an older service), or says a word this version does not know.
    Unknown,
}

impl RunMode {
    /// The mode for the service's word.
    #[must_use]
    pub fn parse(word: &str) -> Self {
        match word {
            "live" => Self::Live,
            "dry" => Self::Dry,
            _ => Self::Unknown,
        }
    }
}

/// The chip tone of a run state (a CSS class of the screen).
#[must_use]
pub const fn state_tone(state: RunState) -> &'static str {
    match state {
        RunState::Succeeded => "on",
        RunState::Failed | RunState::TimedOut | RunState::Interrupted => "attention",
        RunState::AwaitingConfirmation => "waiting",
        RunState::Queued | RunState::Running => "info",
        RunState::Cancelled | RunState::Unknown => "off",
    }
}

/// Whether a run in `state` is over (it will not change by itself).
#[must_use]
pub const fn is_finished(state: RunState) -> bool {
    matches!(
        state,
        RunState::Succeeded | RunState::Failed | RunState::Cancelled | RunState::TimedOut
    )
}

/// What a run state means, in a sentence. `Succeeded` carries the v1 note of the UI plan: a printer
/// that fails after it accepted a batch does not fail the run.
#[must_use]
pub const fn state_sentence(state: RunState) -> &'static str {
    match state {
        RunState::Queued => "This run is waiting for a free place to start.",
        RunState::Running => "This run is working through its steps now.",
        RunState::AwaitingConfirmation => "This run is waiting for a decision from you.",
        RunState::Succeeded => {
            "Succeeded means the flow finished its steps. If a printer fails after it accepted a batch, the run still shows Succeeded: check the batch for the print result."
        }
        RunState::Failed => "This run stopped because something went wrong.",
        RunState::Cancelled => "This run was cancelled before it finished.",
        RunState::TimedOut => "This run took longer than the flow allows and was stopped.",
        RunState::Interrupted => {
            "Reyin was restarted while this run was working. It will not continue by itself, and Reyin ends it as failed if nobody decides within about a day."
        }
        RunState::Unknown => "Reyin does not know this state; this version cannot say more.",
    }
}

/// What a dry run's result says about its state. The state sentences of a run speak of batches and
/// printers; a dry run makes no batch and prints nothing, so a good ending has its own sentence.
#[must_use]
pub const fn dry_state_sentence(state: RunState) -> &'static str {
    match state {
        RunState::Succeeded => "The dry run went through every step.",
        other => state_sentence(other),
    }
}

/// Why a run failed, in a sentence about *this* run (the hub's sentences speak of "the last run").
#[must_use]
pub const fn problem_sentence(problem: RunProblem) -> &'static str {
    match problem {
        RunProblem::StepFailed => "A step of this run failed, so it stopped.",
        RunProblem::Timeout => "This run took too long and was stopped.",
        RunProblem::UnsafeDriver => {
            "This run was stopped: the printer cannot print unattended data safely."
        }
        RunProblem::OutputTooLarge => "This run was stopped: a step produced too much data.",
        RunProblem::MissingValue => {
            "This run was stopped: the incoming data lacked a value the flow needs."
        }
        RunProblem::Cancelled => "This run was cancelled.",
        RunProblem::Internal => "This run stopped because of a problem inside Reyin.",
        RunProblem::RawElementRefused => {
            "This run was stopped: the label design holds a raw printer command, which automation does not print."
        }
        RunProblem::PrintCountUnknown => {
            "This run was stopped: Reyin could not count the labels it would print, so nothing was printed."
        }
        RunProblem::FieldNotExportable => {
            "This run was stopped: a field is not allowed to leave this computer."
        }
        RunProblem::DecisionExpired => {
            "This run was interrupted and nobody decided in time, so Reyin ended it."
        }
        RunProblem::PrintDisabled => {
            "This run was stopped: printing from flows is off. Turn on [batch] enabled in the daemon configuration."
        }
        RunProblem::Other => "This run failed for a reason this version of Reyin does not know.",
    }
}

/// One line of the run list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunRow {
    /// The run's id, for the next call.
    pub id: RunId,
    /// Its state.
    pub state: RunState,
    /// What started it.
    pub trigger: RunTrigger,
    /// Live or dry (a dry run printed and sent nothing).
    pub mode: RunMode,
    /// Unix seconds it started.
    pub started_at: Option<u64>,
    /// Unix seconds it ended.
    pub ended_at: Option<u64>,
    /// Why it failed, when the service gives a code.
    pub problem: Option<RunProblem>,
    /// The excerpt of the message that started it: its redacted shape, with values hidden except at
    /// the fields the flow keeps. `None` when the service sends none or an empty one (an object with
    /// no member, `null`). Read only.
    pub excerpt: Option<DisplayText>,
}

/// The raw texts and numbers of one run of `flow.history`, before they are cleaned.
#[derive(Clone, Copy, Debug, Default)]
pub struct RunParts<'a> {
    /// `run_id`.
    pub run_id: &'a str,
    /// `state`.
    pub state: &'a str,
    /// `trigger_kind`.
    pub trigger_kind: &'a str,
    /// `started_at`, Unix seconds.
    pub started_at: Option<u64>,
    /// `ended_at`, Unix seconds.
    pub ended_at: Option<u64>,
    /// `error_code`.
    pub error_code: Option<&'a str>,
    /// `excerpt`, as text.
    pub excerpt: Option<&'a str>,
}

impl RunRow {
    /// Build a row from the texts of a reply. Every text is cleaned and bounded here.
    #[must_use]
    pub fn from_parts(parts: &RunParts<'_>) -> Self {
        Self {
            id: RunId::new(parts.run_id.chars().take(ID_CHARS).collect()),
            state: RunState::parse(parts.state),
            trigger: RunTrigger::parse(parts.trigger_kind),
            mode: RunMode::Unknown,
            started_at: parts.started_at,
            ended_at: parts.ended_at,
            problem: parts.error_code.map(RunProblem::from_code),
            excerpt: parts
                .excerpt
                .filter(|e| excerpt_has_content(e))
                .map(|e| display_text(e, EXCERPT_CHARS)),
        }
    }

    /// The same row with the mode the service reported (`live` or `dry`).
    #[must_use]
    pub fn with_mode(mut self, word: &str) -> Self {
        self.mode = RunMode::parse(word);
        self
    }

    /// How long it took, when it has both times and they are in order.
    #[must_use]
    pub fn took_secs(&self) -> Option<u64> {
        match (self.started_at, self.ended_at) {
            (Some(start), Some(end)) if end >= start => Some(end - start),
            _ => None,
        }
    }

    /// The "Took" column: `2 s`, `1 min 5 s`, `3 h 2 min`, or nothing while it has not ended.
    #[must_use]
    pub fn took_words(&self) -> Option<String> {
        self.took_secs().map(duration_words)
    }

    /// The one problem line of a bad run: the sentence of its code, or one for its state.
    #[must_use]
    pub fn problem_line(&self) -> Option<&'static str> {
        match (self.problem, self.state) {
            (Some(problem), _) if self.state.is_bad() => Some(problem_sentence(problem)),
            (None, RunState::Failed) => Some(problem_sentence(RunProblem::StepFailed)),
            (None, RunState::TimedOut) => Some(problem_sentence(RunProblem::Timeout)),
            _ => None,
        }
    }
}

/// Whether an excerpt says anything: not empty, not `null`, not an object or list with no member and
/// not an empty string. The service sends `{}` for a run that had no message (a run by hand, a dry
/// run with no sample).
#[must_use]
pub fn excerpt_has_content(text: &str) -> bool {
    if text.trim().is_empty() {
        return false;
    }
    match serde_json::from_str::<serde_json::Value>(text) {
        Ok(serde_json::Value::Null) => false,
        Ok(serde_json::Value::Object(map)) => !map.is_empty(),
        Ok(serde_json::Value::Array(list)) => !list.is_empty(),
        Ok(serde_json::Value::String(s)) => !s.trim().is_empty(),
        // Text that is not JSON is shown as it is.
        Ok(_) | Err(_) => true,
    }
}

/// `2 s`, `1 min 5 s`, `3 h 2 min` for a span in seconds (under a second is `under 1 s`).
#[must_use]
pub fn duration_words(secs: u64) -> String {
    match secs {
        0 => "under 1 s".to_owned(),
        1..=59 => format!("{secs} s"),
        60..=3_599 => match secs % 60 {
            0 => format!("{} min", secs / 60),
            rest => format!("{} min {rest} s", secs / 60),
        },
        _ => match secs % 3_600 / 60 {
            0 => format!("{} h", secs / 3_600),
            rest => format!("{} h {rest} min", secs / 3_600),
        },
    }
}

/// Which states a read of the history is narrowed to. The screen reads every state today; the filter
/// is part of the call so a later view can narrow it without a new method.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunFilter {
    /// Only these states (none listed: every state).
    pub states: Vec<RunState>,
}

impl RunFilter {
    /// The word the service takes in `states` for `state`, or `None` for a state with no word.
    #[must_use]
    pub const fn word(state: RunState) -> Option<&'static str> {
        match state {
            RunState::Queued => Some("queued"),
            RunState::Running => Some("running"),
            RunState::AwaitingConfirmation => Some("awaiting_confirmation"),
            RunState::Succeeded => Some("succeeded"),
            RunState::Failed => Some("failed"),
            RunState::Cancelled => Some("cancelled"),
            RunState::TimedOut => Some("timed_out"),
            RunState::Interrupted => Some("interrupted"),
            RunState::Unknown => None,
        }
    }

    /// Whether a run in `state` passes.
    #[must_use]
    pub fn admits(&self, state: RunState) -> bool {
        self.states.is_empty() || self.states.contains(&state)
    }
}

// ---- one run in detail -------------------------------------------------------------------------

/// The state of one step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepState {
    /// Not reached.
    Pending,
    /// Working.
    Running,
    /// Finished well.
    Succeeded,
    /// Finished with a failure.
    Failed,
    /// Not run.
    Skipped,
    /// Cancelled.
    Cancelled,
    /// Found working when Reyin restarted.
    Interrupted,
    /// A state this version does not know.
    Other,
}

impl StepState {
    /// The state for the service's word.
    #[must_use]
    pub fn parse(word: &str) -> Self {
        match word {
            "pending" => Self::Pending,
            "running" => Self::Running,
            "succeeded" => Self::Succeeded,
            "failed" => Self::Failed,
            "skipped" => Self::Skipped,
            "cancelled" => Self::Cancelled,
            "interrupted" => Self::Interrupted,
            _ => Self::Other,
        }
    }

    /// The word shown for the state.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pending => "Not reached",
            Self::Running => "Working",
            Self::Succeeded => "Done",
            Self::Failed => "Failed",
            Self::Skipped => "Skipped",
            Self::Cancelled => "Cancelled",
            Self::Interrupted => "Interrupted",
            Self::Other => "Not reported",
        }
    }

    /// The chip tone.
    #[must_use]
    pub const fn tone(self) -> &'static str {
        match self {
            Self::Succeeded => "on",
            Self::Failed | Self::Interrupted => "attention",
            Self::Running => "info",
            Self::Pending | Self::Skipped | Self::Cancelled | Self::Other => "off",
        }
    }
}

/// Why a step failed: the service's class of the failed attempt, matched to a fixed sentence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepProblem {
    /// `invalid`.
    Invalid,
    /// `unauthorized`.
    Unauthorized,
    /// `not_found`.
    NotFound,
    /// `rate_limited`.
    RateLimited,
    /// `upstream`.
    Upstream,
    /// `network`.
    Network,
    /// `policy`.
    Policy,
    /// `printer`.
    Printer,
    /// `timeout`.
    Timeout,
    /// `internal`.
    Internal,
    /// A class this version does not know.
    Other,
}

impl StepProblem {
    /// Every class, for tests.
    pub const ALL: [Self; 11] = [
        Self::Invalid,
        Self::Unauthorized,
        Self::NotFound,
        Self::RateLimited,
        Self::Upstream,
        Self::Network,
        Self::Policy,
        Self::Printer,
        Self::Timeout,
        Self::Internal,
        Self::Other,
    ];

    /// The class for the service's `error_code` of a step.
    #[must_use]
    pub fn from_code(code: &str) -> Self {
        match code {
            "invalid" => Self::Invalid,
            "unauthorized" => Self::Unauthorized,
            "not_found" => Self::NotFound,
            "rate_limited" => Self::RateLimited,
            "upstream" => Self::Upstream,
            "network" => Self::Network,
            "policy" => Self::Policy,
            "printer" => Self::Printer,
            "timeout" => Self::Timeout,
            "internal" => Self::Internal,
            _ => Self::Other,
        }
    }

    /// The sentence: what went wrong in plain words. It never holds text of the service.
    #[must_use]
    pub const fn sentence(self) -> &'static str {
        match self {
            Self::Invalid => "The step's settings, or the data it was given, were not usable.",
            Self::Unauthorized => "The web service did not accept the connection's credentials.",
            Self::NotFound => "The thing the step asked for was not there.",
            Self::RateLimited => "The web service asked Reyin to slow down.",
            Self::Upstream => "The web service had a problem and did not answer properly.",
            Self::Network => "Reyin could not reach the web service.",
            Self::Policy => "A safety rule of Reyin did not allow this step.",
            Self::Printer => "The printer side of the step failed.",
            Self::Timeout => "The step took too long.",
            Self::Internal => "A problem inside Reyin stopped the step.",
            Self::Other => "The step failed for a reason this version of Reyin does not know.",
        }
    }
}

/// One step of a run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StepRow {
    /// The step's id as the flow names it.
    pub id: DisplayText,
    /// Where it stands.
    pub state: StepState,
    /// How many tries it has made.
    pub attempts: u32,
    /// Why it failed, when it did.
    pub problem: Option<StepProblem>,
}

impl StepRow {
    /// Build a step from the texts of a reply.
    #[must_use]
    pub fn from_parts(id: &str, state: &str, attempts: u64, error_code: Option<&str>) -> Self {
        Self {
            id: display_text(id, STEP_CHARS),
            state: StepState::parse(state),
            attempts: u32::try_from(attempts).unwrap_or(u32::MAX),
            problem: error_code.map(StepProblem::from_code),
        }
    }

    /// What to say about the step beyond its chip: the failure's sentence, or why a step that did
    /// not run did not.
    #[must_use]
    pub const fn note(&self) -> Option<&'static str> {
        match (self.state, self.problem) {
            (StepState::Failed | StepState::Interrupted, Some(problem)) => Some(problem.sentence()),
            (StepState::Failed, None) => Some("The step failed."),
            (StepState::Interrupted, None) => Some(
                "Reyin restarted while this step was working. It may or may not have finished.",
            ),
            (StepState::Skipped, _) => Some("The step did not run."),
            (StepState::Pending, _) => Some("The run has not reached this step."),
            _ => None,
        }
    }
}

/// The state of a batch a run made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BatchState {
    /// Waiting to start.
    Pending,
    /// Printing.
    Running,
    /// Every label printed.
    Completed,
    /// Finished, and some labels failed.
    CompletedWithFailures,
    /// Failed.
    Failed,
    /// Cancelled.
    Canceled,
    /// A state this version does not know.
    Other,
}

impl BatchState {
    /// The state for the service's word.
    #[must_use]
    pub fn parse(word: &str) -> Self {
        match word {
            "pending" => Self::Pending,
            "running" => Self::Running,
            "completed" => Self::Completed,
            "completed_with_failures" => Self::CompletedWithFailures,
            "failed" => Self::Failed,
            "canceled" | "cancelled" => Self::Canceled,
            _ => Self::Other,
        }
    }

    /// The batch's state in words.
    #[must_use]
    pub const fn sentence(self) -> &'static str {
        match self {
            Self::Pending => "Waiting to be started.",
            Self::Running => "Printing now.",
            Self::Completed => "Finished: every label printed.",
            Self::CompletedWithFailures => "Finished, but some labels did not print.",
            Self::Failed => "Failed.",
            Self::Canceled => "Cancelled.",
            Self::Other => "Reyin does not know this state; this version cannot say more.",
        }
    }
}

/// A batch a run made (a print step hands its labels to one).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BatchRow {
    /// The batch's id.
    pub id: DisplayText,
    /// Where it stands.
    pub state: BatchState,
}

impl BatchRow {
    /// Build a batch from the texts of a reply.
    #[must_use]
    pub fn from_parts(id: &str, state: &str) -> Self {
        Self {
            id: display_text(id, STEP_CHARS),
            state: BatchState::parse(state),
        }
    }
}

/// Why a run that waits for a person is held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hold {
    /// A step is over a print limit.
    Cap,
    /// All automation is paused.
    Paused,
    /// The connection that started it is quarantined.
    Quarantined,
    /// A reason this version does not know.
    Other,
}

impl Hold {
    /// The hold for the service's word.
    #[must_use]
    pub fn parse(word: &str) -> Self {
        match word {
            "cap" => Self::Cap,
            "paused" => Self::Paused,
            "quarantined" => Self::Quarantined,
            _ => Self::Other,
        }
    }

    /// What the run waits for, in a sentence.
    #[must_use]
    pub const fn sentence(self) -> &'static str {
        match self {
            Self::Cap => "This run went over a print limit, so it waits for a decision from you.",
            Self::Paused => "Automation is paused, so this run is waiting.",
            Self::Quarantined => {
                "The connection that started this run is quarantined, so it is waiting."
            }
            Self::Other => "This run is waiting for a reason this version of Reyin does not know.",
        }
    }
}

/// What a waiting run waits for, as the service reports it (only while the service holds the run).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Awaiting {
    /// Why it is held.
    pub hold: Hold,
    /// The step that hit the limit (a limit hold only).
    pub step: Option<DisplayText>,
    /// How many labels that step would print, when the service can count them. It is the count of
    /// that step, not of the whole run: a later step is checked again.
    pub labels: Option<u64>,
}

impl Awaiting {
    /// Build the facts from the texts of a reply.
    #[must_use]
    pub fn from_parts(hold: &str, step: Option<&str>, labels: Option<u64>) -> Self {
        Self {
            hold: Hold::parse(hold),
            step: step.map(|s| display_text(s, STEP_CHARS)),
            labels,
        }
    }

    /// The label count in words: the number, or a fixed line when the service gives none.
    #[must_use]
    pub fn labels_line(&self) -> &'static str {
        match (self.hold, self.labels) {
            (Hold::Cap, None) => {
                "The service does not report how many labels this step would print."
            }
            _ => "",
        }
    }
}

/// The steps, batches and wait of one run, as `flow.run_status` reports them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunDetail {
    /// The run's state now.
    pub state: RunState,
    /// The run's change counter: the next read asks for changes since it.
    pub seq: u64,
    /// The steps, in order (at most [`MAX_STEPS`]).
    pub steps: Vec<StepRow>,
    /// The batches it made (at most [`MAX_BATCHES`]).
    pub batches: Vec<BatchRow>,
    /// What it waits for, when it waits and the service holds it.
    pub awaiting: Option<Awaiting>,
}

impl RunDetail {
    /// A detail with its lists cut to the bounds.
    #[must_use]
    pub fn new(
        state: RunState,
        seq: u64,
        mut steps: Vec<StepRow>,
        mut batches: Vec<BatchRow>,
        awaiting: Option<Awaiting>,
    ) -> Self {
        steps.truncate(MAX_STEPS);
        batches.truncate(MAX_BATCHES);
        Self {
            state,
            seq,
            steps,
            batches,
            awaiting,
        }
    }
}

/// What a watch of a run answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunWatch {
    /// Nothing changed since the change counter that was asked with.
    Unchanged,
    /// The run changed: its detail now.
    Changed(RunDetail),
}

/// What starting a dry run answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunStart {
    /// The run's id.
    pub run: RunId,
    /// Its state when it was created.
    pub state: RunState,
    /// Its change counter.
    pub seq: u64,
}

// ---- the sample of a dry run -------------------------------------------------------------------

/// Why a sample cannot be used (checked here, before anything is sent).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PayloadError {
    /// More than [`SamplePayload::MAX_BYTES`], as typed or as it would be sent.
    TooLong,
    /// Not valid JSON.
    NotJson,
    /// Valid JSON that is not an object.
    NotAnObject,
}

impl PayloadError {
    /// The sentence shown beside the field.
    #[must_use]
    pub const fn sentence(self) -> &'static str {
        match self {
            Self::TooLong => "That is longer than 16 KiB, the most a dry run takes.",
            Self::NotJson => "That is not valid JSON. Check the brackets, quotes and commas.",
            Self::NotAnObject => {
                "The sample must be a JSON object: it starts with { and ends with }."
            }
        }
    }
}

/// A sample message a person typed or pasted for a dry run: a JSON object of at most 16 KiB. It is
/// never logged and never in a `Debug` output, and it is consumed by [`HistoryApi::dry_run`].
pub struct SamplePayload {
    value: serde_json::Value,
    bytes: usize,
}

impl SamplePayload {
    /// The most bytes a sample may have (the service's inline limit, control API 7.3).
    pub const MAX_BYTES: usize = 16 * 1024;

    /// Check the text a person typed. Text of only white space is "no sample" (`Ok(None)`): the dry
    /// run then starts without a message.
    ///
    /// # Errors
    ///
    /// [`PayloadError`] when the text is too long, is not JSON, or is not an object.
    pub fn check(text: &str) -> Result<Option<Self>, PayloadError> {
        if text.len() > Self::MAX_BYTES {
            return Err(PayloadError::TooLong);
        }
        if text.trim().is_empty() {
            return Ok(None);
        }
        let value: serde_json::Value =
            serde_json::from_str(text).map_err(|_| PayloadError::NotJson)?;
        if !value.is_object() {
            return Err(PayloadError::NotAnObject);
        }
        // The service measures the value it receives, not the text typed: `1e2` is sent as `100.0`.
        if serde_json::to_vec(&value).map_or(true, |bytes| bytes.len() > Self::MAX_BYTES) {
            return Err(PayloadError::TooLong);
        }
        Ok(Some(Self {
            value,
            bytes: text.len(),
        }))
    }

    /// The sample as JSON, for the request (host adapters only).
    #[must_use]
    pub fn to_value(&self) -> serde_json::Value {
        self.value.clone()
    }

    /// How many bytes the text had.
    #[must_use]
    pub const fn bytes(&self) -> usize {
        self.bytes
    }
}

impl std::fmt::Debug for SamplePayload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SamplePayload({} bytes)", self.bytes)
    }
}

// ---- the trait ---------------------------------------------------------------------------------

/// The Run history area's calls on the daemon's control API.
#[async_trait(?Send)]
pub trait HistoryApi {
    /// `flow.history`: one page of a flow's runs, newest first. The page holds at most the request's
    /// limit. A flow the service does not know is [`ApiErrorKind::NotFound`]. A read.
    async fn flow_history(
        &self,
        flow: &FlowId,
        filter: RunFilter,
        page: PageRequest,
        after: Option<Cursor>,
    ) -> Result<Page<RunRow>, ApiError>;

    /// `flow.run_status`: the steps, batches and wait of a run. A run the service does not know is
    /// [`ApiErrorKind::NotFound`]. A read.
    async fn run_detail(&self, run: &RunId) -> Result<RunDetail, ApiError>;

    /// `flow.run_status` with the change counter of the last answer: [`RunWatch::Unchanged`] when
    /// nothing changed. A read.
    async fn watch_run(&self, run: &RunId, since_seq: u64) -> Result<RunWatch, ApiError>;

    /// `flow.run` with `mode: dry`: start a run that prints and sends nothing, with `payload` as
    /// the message that starts it (none: no message). Only for a flow that is switched on: the
    /// service refuses a dry run of a flow that is off, and the answer is
    /// [`ApiErrorKind::Refused`] with the code [`CODE_FLOW_OFF`]. It changes state (it makes a run),
    /// needs no confirmation, and is listed in `UNCONFIRMED_MUTATIONS`.
    async fn dry_run(
        &self,
        flow: &FlowId,
        payload: Option<SamplePayload>,
    ) -> Result<RunStart, ApiError>;
}

// ---- the in-memory implementation --------------------------------------------------------------

/// One call the fake was asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HistoryCall {
    /// `flow_history`.
    FlowHistory {
        /// The states asked for.
        states: Vec<RunState>,
        /// The page size asked for.
        limit: u32,
        /// Where the page started, if not at the start.
        after: Option<Cursor>,
    },
    /// `run_detail`.
    RunDetail,
    /// `watch_run`, with the change counter it carried.
    Watch {
        /// The counter.
        since_seq: u64,
    },
    /// `dry_run`. The sample is kept as text in the call log of the fake only (a test double).
    DryRun {
        /// The sample, as JSON text, if one was given.
        payload: Option<String>,
    },
}

/// What the fake answers. Set the fields you need; the rest answers like a service with no runs.
#[derive(Clone, Debug)]
pub struct HistoryScript {
    /// The runs of each flow, newest first.
    pub runs: Vec<(FlowId, Vec<RunRow>)>,
    /// The detail of each run.
    pub details: Vec<(RunId, RunDetail)>,
    /// What starting a dry run answers.
    pub start: RunStart,
    /// When set, every call fails with this error.
    pub failing: Option<ApiError>,
    /// When set, `dry_run` fails with this error (after the flow check).
    pub dry_failing: Option<ApiError>,
    /// How many turns of the executor a call waits before it answers. The answer is the one the
    /// script held when the call came in, not when it ends, so a test can make a slow answer arrive
    /// after a fresher one.
    pub delay_turns: u32,
    /// When not empty, only `flow_history` calls for these flows wait `delay_turns` (so two reads
    /// that start together can end in the other order).
    pub slow_flows: Vec<FlowId>,
    /// When not empty, only `run_detail` and `watch_run` calls for these runs wait `delay_turns`.
    pub slow_runs: Vec<RunId>,
}

impl Default for HistoryScript {
    fn default() -> Self {
        Self {
            runs: Vec::new(),
            details: Vec::new(),
            start: RunStart {
                run: RunId::new("dry-1".to_owned()),
                state: RunState::Queued,
                seq: 1,
            },
            failing: None,
            dry_failing: None,
            delay_turns: 0,
            slow_flows: Vec::new(),
            slow_runs: Vec::new(),
        }
    }
}

/// The History area of [`crate::screens::fakes::FakeAutomationApi`]: scripted replies and a call log.
#[derive(Default)]
pub struct HistoryFake {
    script: Mutex<HistoryScript>,
    calls: Mutex<Vec<HistoryCall>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl HistoryFake {
    /// Change the script.
    pub fn script(&self, change: impl FnOnce(&mut HistoryScript)) {
        change(&mut lock(&self.script));
    }

    /// The calls so far, oldest first.
    #[must_use]
    pub fn calls(&self) -> Vec<HistoryCall> {
        lock(&self.calls).clone()
    }

    /// Seed every text field with the corpus string `text` (for hostile-screen tests). The flow is
    /// the one the hub's fake seeds (`hostile`).
    pub fn seed_hostile(&self, text: &str) {
        // The id of a run carries the string too (an id is drawn into attributes), cut as the row
        // cuts it, so the detail is found by the id the list gave.
        let hostile_run_id = |n: u64, text: &str| {
            RunId::new(format!("run-{n}-{text}").chars().take(ID_CHARS).collect())
        };
        self.script(|s| {
            let run = |n: u64, state: &str, code: Option<&str>| {
                RunRow::from_parts(&RunParts {
                    run_id: &format!("run-{n}-{text}"),
                    state,
                    trigger_kind: "event",
                    started_at: Some(1_700_000_000 + n),
                    ended_at: Some(1_700_000_003 + n),
                    error_code: code,
                    excerpt: Some(text),
                })
            };
            s.runs = vec![(
                FlowId::new("hostile".to_owned()),
                vec![
                    run(1, "failed", Some("step_failed")),
                    run(2, "awaiting_confirmation", None),
                    run(3, "succeeded", None),
                ],
            )];
            let detail = |state: RunState| {
                RunDetail::new(
                    state,
                    7,
                    vec![
                        StepRow::from_parts(text, "failed", 3, Some("network")),
                        StepRow::from_parts(text, "succeeded", 1, None),
                    ],
                    vec![BatchRow::from_parts(text, "completed")],
                    Some(Awaiting::from_parts("cap", Some(text), Some(240))),
                )
            };
            s.details = vec![
                (hostile_run_id(1, text), detail(RunState::Failed)),
                (
                    hostile_run_id(2, text),
                    detail(RunState::AwaitingConfirmation),
                ),
                (hostile_run_id(3, text), detail(RunState::Succeeded)),
            ];
        });
    }
}

/// A future that is pending for a number of executor turns and then ready.
struct Turns(u32);

impl std::future::Future for Turns {
    type Output = ();

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<()> {
        if self.0 == 0 {
            std::task::Poll::Ready(())
        } else {
            self.0 -= 1;
            cx.waker().wake_by_ref();
            std::task::Poll::Pending
        }
    }
}

#[async_trait(?Send)]
impl HistoryApi for super::super::fakes::FakeAutomationApi {
    async fn flow_history(
        &self,
        flow: &FlowId,
        filter: RunFilter,
        page: PageRequest,
        after: Option<Cursor>,
    ) -> Result<Page<RunRow>, ApiError> {
        let fake = &self.history;
        lock(&fake.calls).push(HistoryCall::FlowHistory {
            states: filter.states.clone(),
            limit: page.limit(),
            after: after.clone(),
        });
        let (answer, delay) = {
            let script = lock(&fake.script);
            let answer = match &script.failing {
                Some(error) => Err(error.clone()),
                None => match script.runs.iter().find(|(id, _)| id == flow) {
                    None => Err(ApiError::new(ApiErrorKind::NotFound)),
                    Some((_, rows)) => {
                        let rows: Vec<&RunRow> =
                            rows.iter().filter(|r| filter.admits(r.state)).collect();
                        // The cursor is a decimal index, like the other fakes.
                        let start = after
                            .as_ref()
                            .and_then(|c| c.as_str().parse::<usize>().ok())
                            .unwrap_or(0)
                            .min(rows.len());
                        let end = start.saturating_add(page.limit() as usize).min(rows.len());
                        let next = (end < rows.len()).then(|| Cursor::new(end.to_string()));
                        Ok(Page::new(
                            rows[start..end].iter().map(|r| (*r).clone()).collect(),
                            page,
                            next,
                            None,
                        ))
                    }
                },
            };
            let slow = script.slow_flows.is_empty() || script.slow_flows.contains(flow);
            (answer, if slow { script.delay_turns } else { 0 })
        };
        Turns(delay).await;
        answer
    }

    async fn run_detail(&self, run: &RunId) -> Result<RunDetail, ApiError> {
        let fake = &self.history;
        lock(&fake.calls).push(HistoryCall::RunDetail);
        let (answer, delay) = {
            let script = lock(&fake.script);
            let answer = match &script.failing {
                Some(error) => Err(error.clone()),
                None => script
                    .details
                    .iter()
                    .find(|(id, _)| id == run)
                    .map(|(_, detail)| detail.clone())
                    .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound)),
            };
            let slow = script.slow_runs.is_empty() || script.slow_runs.contains(run);
            (answer, if slow { script.delay_turns } else { 0 })
        };
        Turns(delay).await;
        answer
    }

    async fn watch_run(&self, run: &RunId, since_seq: u64) -> Result<RunWatch, ApiError> {
        let fake = &self.history;
        lock(&fake.calls).push(HistoryCall::Watch { since_seq });
        let (answer, delay) = {
            let script = lock(&fake.script);
            let answer = match &script.failing {
                Some(error) => Err(error.clone()),
                None => script
                    .details
                    .iter()
                    .find(|(id, _)| id == run)
                    .map(|(_, detail)| {
                        if detail.seq == since_seq {
                            RunWatch::Unchanged
                        } else {
                            RunWatch::Changed(detail.clone())
                        }
                    })
                    .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound)),
            };
            let slow = script.slow_runs.is_empty() || script.slow_runs.contains(run);
            (answer, if slow { script.delay_turns } else { 0 })
        };
        Turns(delay).await;
        answer
    }

    async fn dry_run(
        &self,
        flow: &FlowId,
        payload: Option<SamplePayload>,
    ) -> Result<RunStart, ApiError> {
        let fake = &self.history;
        lock(&fake.calls).push(HistoryCall::DryRun {
            payload: payload.as_ref().map(|p| p.to_value().to_string()),
        });
        // The service refuses a dry run of a flow that is off.
        let mut enabled = None;
        self.hub.script(|s| {
            enabled = s.flows.iter().find(|f| &f.id == flow).map(|f| f.enabled);
        });
        let (answer, delay) = {
            let script = lock(&fake.script);
            let answer = match (&script.failing, enabled, &script.dry_failing) {
                (Some(error), _, _) | (None, _, Some(error)) if enabled != Some(false) => {
                    Err(error.clone())
                }
                (_, None, _) => Err(ApiError::new(ApiErrorKind::NotFound)),
                (_, Some(false), _) => {
                    Err(ApiError::new(ApiErrorKind::Refused).with_code(CODE_FLOW_OFF))
                }
                _ => Ok(script.start.clone()),
            };
            (answer, script.delay_turns)
        };
        Turns(delay).await;
        answer
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::screens::automation::hub::FlowRow;
    use crate::screens::fakes::FakeAutomationApi;
    use std::future::Future;
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    /// Run a future that is ready at once (the fakes never wait, unless a script says so).
    fn ready<F: Future>(future: F) -> F::Output {
        let mut future = pin!(future);
        let mut cx = Context::from_waker(Waker::noop());
        loop {
            if let Poll::Ready(value) = future.as_mut().poll(&mut cx) {
                return value;
            }
        }
    }

    fn flow(id: &str) -> FlowId {
        FlowId::new(id.to_owned())
    }

    fn row(n: u64, state: &str) -> RunRow {
        RunRow::from_parts(&RunParts {
            run_id: &format!("run-{n}"),
            state,
            trigger_kind: "event",
            started_at: Some(1_700_000_000 + n),
            ended_at: Some(1_700_000_002 + n),
            error_code: None,
            excerpt: None,
        })
    }

    #[test]
    fn run_row_and_detail_for_each_run_state() {
        for (word, state, finished) in [
            ("queued", RunState::Queued, false),
            ("running", RunState::Running, false),
            (
                "awaiting_confirmation",
                RunState::AwaitingConfirmation,
                false,
            ),
            ("succeeded", RunState::Succeeded, true),
            ("failed", RunState::Failed, true),
            ("cancelled", RunState::Cancelled, true),
            ("timed_out", RunState::TimedOut, true),
            ("interrupted", RunState::Interrupted, false),
        ] {
            let run = row(1, word);
            assert_eq!(run.state, state, "{word}");
            assert_eq!(is_finished(state), finished, "{word}");
            assert!(!state_sentence(state).is_empty());
            assert!(!state_tone(state).is_empty());
            assert_eq!(RunFilter::word(state), Some(word));
            let detail = RunDetail::new(state, 4, vec![], vec![], None);
            assert_eq!(detail.state, state);
        }
        // A state this version does not know is generic and has no filter word.
        let odd = row(1, "exploded");
        assert_eq!(odd.state, RunState::Unknown);
        assert_eq!(RunFilter::word(RunState::Unknown), None);
        assert!(state_sentence(RunState::Unknown).contains("does not know"));
        // The v1 note: a printer failure after acceptance does not fail a run.
        assert!(state_sentence(RunState::Succeeded).contains("still shows Succeeded"));
    }

    #[test]
    fn error_codes_have_sentences() {
        let mut seen = Vec::new();
        for problem in RunProblem::ALL {
            let sentence = problem_sentence(problem);
            assert!(
                sentence.contains("this run") || sentence.contains("This run"),
                "{sentence}"
            );
            assert!(!sentence.contains("last run"), "{sentence}");
            assert!(!seen.contains(&sentence), "duplicate: {sentence}");
            seen.push(sentence);
        }
        let mut steps = Vec::new();
        for problem in StepProblem::ALL {
            let sentence = problem.sentence();
            assert!(sentence.ends_with('.'));
            assert!(!steps.contains(&sentence), "duplicate: {sentence}");
            steps.push(sentence);
        }
        // A code this version does not know is generic and never shown as text.
        assert_eq!(StepProblem::from_code("<script>"), StepProblem::Other);
        assert!(!StepProblem::Other.sentence().contains("script"));
        let run = RunRow::from_parts(&RunParts {
            run_id: "r",
            state: "failed",
            error_code: Some("<script>alert(1)</script>"),
            ..RunParts::default()
        });
        assert_eq!(run.problem, Some(RunProblem::Other));
        assert!(!run.problem_line().unwrap().contains('<'));
        // A failed run with no code still says something; a good run says nothing.
        let none = RunRow::from_parts(&RunParts {
            run_id: "r",
            state: "failed",
            ..RunParts::default()
        });
        assert_eq!(
            none.problem_line(),
            Some(problem_sentence(RunProblem::StepFailed))
        );
        assert_eq!(row(1, "succeeded").problem_line(), None);
    }

    #[test]
    fn took_is_shown_only_when_both_times_are_in_order() {
        let mut run = row(1, "succeeded");
        run.started_at = Some(100);
        run.ended_at = Some(102);
        assert_eq!(run.took_words().as_deref(), Some("2 s"));
        run.ended_at = Some(100);
        assert_eq!(run.took_words().as_deref(), Some("under 1 s"));
        run.ended_at = Some(99);
        assert_eq!(run.took_words(), None);
        run.ended_at = None;
        assert_eq!(run.took_words(), None);
        assert_eq!(duration_words(65), "1 min 5 s");
        assert_eq!(duration_words(120), "2 min");
        assert_eq!(duration_words(3_600), "1 h");
        assert_eq!(duration_words(7_320), "2 h 2 min");
    }

    #[test]
    fn a_run_row_cleans_and_bounds_its_text() {
        let long = "x".repeat(5_000);
        let run = RunRow::from_parts(&RunParts {
            run_id: &long,
            state: "succeeded",
            trigger_kind: "teleport",
            excerpt: Some("<b>hi</b>\u{202E}\n"),
            ..RunParts::default()
        });
        assert_eq!(run.id.as_str().chars().count(), ID_CHARS);
        assert_eq!(run.trigger, RunTrigger::Other);
        assert_eq!(run.excerpt.unwrap().as_str(), "<b>hi</b> ");
        let big = RunRow::from_parts(&RunParts {
            run_id: "r",
            excerpt: Some(&long),
            ..RunParts::default()
        });
        assert_eq!(big.excerpt.unwrap().chars(), EXCERPT_CHARS);
        // An empty excerpt is none.
        assert!(
            RunRow::from_parts(&RunParts {
                run_id: "r",
                excerpt: Some(""),
                ..RunParts::default()
            })
            .excerpt
            .is_none()
        );
    }

    #[test]
    fn a_detail_is_bounded_and_a_step_explains_itself() {
        let steps: Vec<StepRow> = (0..MAX_STEPS + 30)
            .map(|n| StepRow::from_parts(&format!("s{n}"), "succeeded", 1, None))
            .collect();
        let batches: Vec<BatchRow> = (0..MAX_BATCHES + 30)
            .map(|n| BatchRow::from_parts(&format!("b{n}"), "pending"))
            .collect();
        let detail = RunDetail::new(RunState::Running, 1, steps, batches, None);
        assert_eq!(detail.steps.len(), MAX_STEPS);
        assert_eq!(detail.batches.len(), MAX_BATCHES);
        let failed = StepRow::from_parts("a", "failed", 3, Some("printer"));
        assert_eq!(failed.attempts, 3);
        assert_eq!(failed.note(), Some(StepProblem::Printer.sentence()));
        assert_eq!(
            StepRow::from_parts("a", "skipped", 0, None).note(),
            Some("The step did not run.")
        );
        assert_eq!(StepRow::from_parts("a", "succeeded", 1, None).note(), None);
        // Counts that do not fit are clamped, never wrapped.
        assert_eq!(
            StepRow::from_parts("a", "running", u64::MAX, None).attempts,
            u32::MAX
        );
        assert_eq!(BatchState::parse("canceled"), BatchState::Canceled);
        assert_eq!(BatchState::parse("lost"), BatchState::Other);
    }

    #[test]
    fn awaiting_facts_say_only_what_the_service_reports() {
        let cap = Awaiting::from_parts("cap", Some("print_a"), Some(240));
        assert_eq!((cap.hold, cap.labels), (Hold::Cap, Some(240)));
        assert_eq!(cap.labels_line(), "");
        let unknown_count = Awaiting::from_parts("cap", Some("batch_a"), None);
        assert!(unknown_count.labels_line().contains("does not report"));
        let paused = Awaiting::from_parts("paused", None, None);
        assert_eq!(paused.hold, Hold::Paused);
        assert_eq!(paused.labels_line(), "");
        assert_eq!(Hold::parse("new_thing"), Hold::Other);
        assert!(Hold::Other.sentence().contains("does not know"));
    }

    #[test]
    fn payload_over_16_kib_is_refused_locally() {
        assert_eq!(SamplePayload::MAX_BYTES, 16 * 1024);
        let pad = "a".repeat(SamplePayload::MAX_BYTES);
        let over = format!("{{\"k\":\"{pad}\"}}");
        assert_eq!(
            SamplePayload::check(&over).unwrap_err(),
            PayloadError::TooLong
        );
        // Exactly at the limit is accepted.
        let fill = SamplePayload::MAX_BYTES - "{\"k\":\"\"}".len();
        let at = format!("{{\"k\":\"{}\"}}", "a".repeat(fill));
        assert_eq!(at.len(), SamplePayload::MAX_BYTES);
        let ok = SamplePayload::check(&at).unwrap().unwrap();
        assert_eq!(ok.bytes(), SamplePayload::MAX_BYTES);
        // Not JSON, and JSON that is not an object.
        assert_eq!(
            SamplePayload::check("{oops").unwrap_err(),
            PayloadError::NotJson
        );
        for other in ["[1,2]", "\"text\"", "7", "null", "true"] {
            assert_eq!(
                SamplePayload::check(other).unwrap_err(),
                PayloadError::NotAnObject,
                "{other}"
            );
        }
        // Nothing typed is "no sample".
        assert!(SamplePayload::check("").unwrap().is_none());
        assert!(SamplePayload::check(" \n\t ").unwrap().is_none());
        // A deeply nested object is an error, not a crash.
        let deep = format!("{}{}", "[".repeat(5_000), "]".repeat(5_000));
        assert!(SamplePayload::check(&deep).is_err());
        for error in [
            PayloadError::TooLong,
            PayloadError::NotJson,
            PayloadError::NotAnObject,
        ] {
            assert!(error.sentence().ends_with('.'));
        }
    }

    #[test]
    fn a_sample_is_measured_as_it_would_be_sent() {
        // `1e2` is 3 bytes typed and 5 as the service receives it (`100.0`): 3,500 of them pass the
        // typed check (under 16 KiB) and not the sent one (over).
        let list = vec!["1e2"; 3_500].join(",");
        let text = format!("{{\"k\":[{list}]}}");
        assert!(text.len() < SamplePayload::MAX_BYTES, "{}", text.len());
        assert_eq!(
            SamplePayload::check(&text).unwrap_err(),
            PayloadError::TooLong
        );
        let few = vec!["1e2"; 100].join(",");
        assert!(
            SamplePayload::check(&format!("{{\"k\":[{few}]}}"))
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn empty_excerpt_object_is_none() {
        for empty in ["{}", " {} ", "null", "[]", "\"\"", "", "  "] {
            assert!(!excerpt_has_content(empty), "{empty:?}");
            let run = RunRow::from_parts(&RunParts {
                run_id: "r",
                excerpt: Some(empty),
                ..RunParts::default()
            });
            assert!(run.excerpt.is_none(), "{empty:?}");
        }
        for kept in [
            "{\"order\":\"[hidden]\"}",
            "[1]",
            "plain text",
            "{\"a\":{}}",
            "7",
        ] {
            assert!(excerpt_has_content(kept), "{kept:?}");
        }
    }

    #[test]
    fn a_dry_run_that_succeeded_does_not_speak_of_batches() {
        assert!(!dry_state_sentence(RunState::Succeeded).contains("batch"));
        assert!(!dry_state_sentence(RunState::Succeeded).contains("printer"));
        for state in [RunState::Failed, RunState::Running, RunState::TimedOut] {
            assert_eq!(dry_state_sentence(state), state_sentence(state));
        }
    }

    #[test]
    fn a_sample_never_shows_in_debug_output() {
        let secret = "cust_CANARY_7731_secret_value";
        let payload = SamplePayload::check(&format!("{{\"name\":\"{secret}\"}}"))
            .unwrap()
            .unwrap();
        let shown = format!("{payload:?}");
        assert!(
            !shown.contains(secret) && !shown.contains("name"),
            "{shown}"
        );
        assert!(shown.contains("bytes"));
    }

    #[test]
    fn fake_history_api_records_calls_and_scripts_replies() {
        let api = FakeAutomationApi::new();
        // Nothing scripted: the flow is not found, and the call is logged.
        let err = ready(api.flow_history(
            &flow("shop"),
            RunFilter::default(),
            PageRequest::control(25),
            None,
        ))
        .expect_err("unknown");
        assert_eq!(err.kind, ApiErrorKind::NotFound);
        api.history().script(|s| {
            s.runs = vec![(
                flow("shop"),
                (0..30)
                    .map(|n| {
                        row(
                            n,
                            if n.is_multiple_of(2) {
                                "succeeded"
                            } else {
                                "failed"
                            },
                        )
                    })
                    .collect(),
            )];
        });
        // A page is never longer than the limit, and the cursor continues where it stopped.
        let first = ready(api.flow_history(
            &flow("shop"),
            RunFilter::default(),
            PageRequest::control(25),
            None,
        ))
        .unwrap();
        assert_eq!(first.items().len(), 25);
        let next = first.next.clone().expect("more runs");
        let second = ready(api.flow_history(
            &flow("shop"),
            RunFilter::default(),
            PageRequest::control(25),
            Some(next),
        ))
        .unwrap();
        assert_eq!(second.items().len(), 5);
        assert!(second.next.is_none());
        // A filter narrows the rows.
        let failed = ready(api.flow_history(
            &flow("shop"),
            RunFilter {
                states: vec![RunState::Failed],
            },
            PageRequest::control(100),
            None,
        ))
        .unwrap();
        assert_eq!(failed.items().len(), 15);
        // A request above the cap still gets at most the cap.
        let huge = ready(api.flow_history(
            &flow("shop"),
            RunFilter::default(),
            PageRequest::control(u32::MAX),
            None,
        ))
        .unwrap();
        assert!(huge.items().len() <= 100);
        let calls = api.history().calls();
        assert_eq!(calls.len(), 5);
        assert!(matches!(
            &calls[0],
            HistoryCall::FlowHistory {
                limit: 25,
                after: None,
                ..
            }
        ));
    }

    #[test]
    fn fake_watch_answers_unchanged_for_the_same_counter() {
        let api = FakeAutomationApi::new();
        let id = RunId::new("run-1".to_owned());
        api.history().script(|s| {
            s.details = vec![(
                id.clone(),
                RunDetail::new(RunState::Running, 5, vec![], vec![], None),
            )];
        });
        assert_eq!(ready(api.watch_run(&id, 5)).unwrap(), RunWatch::Unchanged);
        assert!(matches!(
            ready(api.watch_run(&id, 4)).unwrap(),
            RunWatch::Changed(d) if d.seq == 5
        ));
        let missing = ready(api.watch_run(&RunId::new("nope".to_owned()), 0));
        assert_eq!(missing.unwrap_err().kind, ApiErrorKind::NotFound);
        assert_eq!(ready(api.run_detail(&id)).unwrap().seq, 5);
    }

    #[test]
    fn dry_run_refused_for_a_disabled_flow() {
        let api = FakeAutomationApi::new();
        api.hub().script(|s| {
            s.flows = vec![
                FlowRow::basic("on", "On flow", true),
                FlowRow::basic("off", "Off flow", false),
            ];
        });
        // A flow that is on starts a run; the sample reaches the call.
        let sample = SamplePayload::check("{\"a\":1}").unwrap();
        let start = ready(api.dry_run(&flow("on"), sample)).unwrap();
        assert_eq!(start.run.as_str(), "dry-1");
        // A flow that is off is refused with the fixed code, as the service does.
        let err = ready(api.dry_run(&flow("off"), None)).unwrap_err();
        assert_eq!(err.kind, ApiErrorKind::Refused);
        assert_eq!(err.code, Some(CODE_FLOW_OFF));
        // An unknown flow is not found.
        let err = ready(api.dry_run(&flow("nothing"), None)).unwrap_err();
        assert_eq!(err.kind, ApiErrorKind::NotFound);
        let calls = api.history().calls();
        assert_eq!(calls.len(), 3);
        assert!(matches!(
            &calls[0],
            HistoryCall::DryRun { payload: Some(p) } if p == "{\"a\":1}"
        ));
    }

    #[test]
    fn a_scripted_failure_fails_every_call() {
        let api = FakeAutomationApi::new();
        api.history()
            .script(|s| s.failing = Some(ApiError::new(ApiErrorKind::Busy)));
        let id = RunId::new("run-1".to_owned());
        assert_eq!(
            ready(api.run_detail(&id)).unwrap_err().kind,
            ApiErrorKind::Busy
        );
        assert_eq!(
            ready(api.watch_run(&id, 0)).unwrap_err().kind,
            ApiErrorKind::Busy
        );
    }
}
