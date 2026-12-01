//! The state of the Run history screen, without any UI toolkit: the flow chooser, the runs
//! of the chosen flow with their memory bound ([`RunsModel`]), one run open in detail
//! ([`OpenRun`]), the dry run panel ([`DryModel`]) and what a person can do on the screen
//! ([`HistoryAction`]).
//!
//! **What changes anything.** Of the actions only [`HistoryAction::RunDry`] makes a call that
//! changes state, and it only starts a dry run (nothing is printed or sent; test
//! `no_action_variant_changes_state_but_the_dry_run`). There is no live run and no run again on this
//! screen. Answering a waiting run (print, try again, stop) is the answer panel's, not this model's
//! (`answers.rs`).
//!
//! **Stale answers.** The model counts the reads that replace what is shown: the flow list, the runs
//! of a flow, the open run and the dry run each have a count that goes up when what they show is
//! replaced. An answer asked for under an older count, or for another flow or run than the one
//! shown now, is dropped (tests `a_stale_*`).
//!
//! **The sample of a dry run** lives here only while it is typed (`DryModel::set_sample`, at most
//! one byte over the limit is kept) and is taken out by [`HistoryModel::submit_dry`], which clears
//! it before anything is sent, whatever the outcome (test `the_sample_is_gone_after_submit`).

use super::history::{
    CODE_FLOW_OFF, PayloadError, RUN_MEMORY_CAP, RunDetail, RunId, RunRow, RunStart, RunWatch,
    SERVICE_RUN_WINDOW, SamplePayload, is_finished,
};
use super::hub::{FlowId, FlowRow, FlowState, RunState};
use crate::screens::api::{ApiError, ApiErrorKind, Cursor, Page};
use crate::screens::nav::{ActionKind, StructuredAction};
use crate::screens::text::DisplayText;
use std::time::Duration;

/// How often the open run is read while it works.
pub const WATCH_ACTIVE: Duration = Duration::from_secs(2);
/// How often the open run is read while it waits for a person (it only changes from outside).
pub const WATCH_WAITING: Duration = Duration::from_secs(10);
/// How often a dry run is read until it ends.
pub const WATCH_DRY: Duration = Duration::from_secs(1);
/// How many reads a dry run gets before the screen stops asking and says where to look.
pub const DRY_MAX_WATCHES: u32 = 120;
/// How often the run list of the chosen flow is read again.
pub const REFRESH_RUNS: Duration = Duration::from_secs(15);

/// Said under the run list when a row does not say whether it was a dry run (a service older than
/// the `mode` member of `flow.history`).
pub const DRY_NOTE: &str = "A run started by hand may be a dry run. This list does not say which.";
/// Said when a flow's list is as long as the service lists it: `flow.history` reads the newest 200
/// runs of a flow ([`SERVICE_RUN_WINDOW`]) and nothing older, so the list looks complete and is not.
pub const RUNS_WINDOW: &str = "Showing the newest 200 runs. The service lists no older ones.";
/// Said when the screen keeps only the newest runs (a bound for a service that lists more).
pub const RUNS_CAPPED: &str =
    "Only the newest 1,000 runs are loaded here. Older ones are not shown.";
/// Said above an excerpt: what it is (the service redacts it; the values shown are the fields the
/// flow keeps).
pub const EXCERPT_NOTE: &str = "The service kept this outline of the message that started the run. Values are hidden except at the fields the flow keeps. It is shown as text.";
/// Said by the dry run panel before and after it runs.
pub const DRY_PROMISE: &str =
    "A dry run goes through the flow's steps without printing or sending anything.";
/// Said by the result of a dry run.
pub const DRY_RESULT_NOTE: &str = "Nothing was printed or sent. This shows each step's result, not what it would have printed or sent.";

/// What a person can do on the screen.
#[derive(Clone, PartialEq)]
pub enum HistoryAction {
    /// Read the flows again (Try again, Check again).
    Reload,
    /// Read the next page of flows.
    MoreFlows,
    /// Choose a flow: its runs are read.
    Choose(FlowId),
    /// Read the next page of the chosen flow's runs.
    MoreRuns,
    /// Read the chosen flow's runs again from the newest.
    ReloadRuns,
    /// Open a run in detail.
    OpenRun(RunId),
    /// Close the run and go back to the list.
    CloseRun,
    /// Open the dry run panel.
    OpenDry,
    /// Close the dry run panel.
    CloseDry,
    /// The text of the sample changed.
    EditSample(String),
    /// Start a dry run with the sample (or none).
    RunDry,
    /// Go back to the sample after a dry run could not start.
    EditAgain,
}

/// A `Debug` that names the action and never prints the sample a person typed: `EditSample` shows its
/// length only.
impl std::fmt::Debug for HistoryAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Reload => f.write_str("Reload"),
            Self::MoreFlows => f.write_str("MoreFlows"),
            Self::Choose(flow) => f.debug_tuple("Choose").field(flow).finish(),
            Self::MoreRuns => f.write_str("MoreRuns"),
            Self::ReloadRuns => f.write_str("ReloadRuns"),
            Self::OpenRun(run) => f.debug_tuple("OpenRun").field(run).finish(),
            Self::CloseRun => f.write_str("CloseRun"),
            Self::OpenDry => f.write_str("OpenDry"),
            Self::CloseDry => f.write_str("CloseDry"),
            Self::EditSample(text) => write!(f, "EditSample({} bytes)", text.len()),
            Self::RunDry => f.write_str("RunDry"),
            Self::EditAgain => f.write_str("EditAgain"),
        }
    }
}

impl HistoryAction {
    /// Whether the action makes a call that changes state. Only the dry run does.
    #[must_use]
    pub const fn changes_state(&self) -> bool {
        match self {
            Self::RunDry => true,
            Self::Reload
            | Self::MoreFlows
            | Self::Choose(_)
            | Self::MoreRuns
            | Self::ReloadRuns
            | Self::OpenRun(_)
            | Self::CloseRun
            | Self::OpenDry
            | Self::CloseDry
            | Self::EditSample(_)
            | Self::EditAgain => false,
        }
    }
}

// ---- the flow chooser --------------------------------------------------------------------------

/// The states of the flow chooser.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HistoryState {
    /// Reading the first page of flows.
    Loading,
    /// Read, and no flow has a history to show.
    Empty,
    /// The service answered with an error; what was read stays on screen.
    ErrorReading(ApiErrorKind),
    /// The service could not be reached: the chooser is hidden.
    Offline,
    /// Flows to choose from.
    List,
}

impl HistoryState {
    /// The sentence for the state. An error sentence is the fixed one of its kind.
    #[must_use]
    pub fn reason(self) -> DisplayText {
        match self {
            Self::Loading => DisplayText::fixed_sentence(
                "Reading your flows from the background service\u{2026}",
            ),
            Self::Empty => DisplayText::fixed_sentence(
                "There is no flow yet, so there is no run history. Make a flow in the Flows tab; its runs are listed here.",
            ),
            Self::ErrorReading(kind) => DisplayText::fixed_sentence(kind.sentence()),
            Self::Offline => DisplayText::fixed_sentence(
                "Reyin could not reach its background service, so the run history cannot be shown. Start the service, then check again.",
            ),
            Self::List => DisplayText::fixed_sentence("Your flows."),
        }
    }

    /// The one thing a person can do: read again. Loading has none (it is already reading).
    #[must_use]
    pub fn action(self) -> Option<StructuredAction> {
        match self {
            Self::ErrorReading(_) => Some(StructuredAction {
                kind: ActionKind::CheckAgain,
                label: "Try again",
            }),
            Self::Offline | Self::Empty | Self::List => Some(StructuredAction {
                kind: ActionKind::CheckAgain,
                label: "Check again",
            }),
            Self::Loading => None,
        }
    }
}

/// One flow of the chooser.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowChoice {
    /// The flow's id, for the next call.
    pub id: FlowId,
    /// The flow's name.
    pub name: DisplayText,
    /// Whether the flow is switched on (a dry run needs it).
    pub enabled: bool,
}

impl FlowChoice {
    /// The choice for a row of the flow list, or `None` for a flow that exists only as a held import
    /// (it has never run, so it has no history).
    #[must_use]
    pub fn of(row: &FlowRow) -> Option<Self> {
        (row.state == FlowState::ActiveRevision).then(|| Self {
            id: row.id.clone(),
            name: row.name.clone(),
            enabled: row.enabled,
        })
    }
}

// ---- the runs of one flow ----------------------------------------------------------------------

/// The states of the run list of the chosen flow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunsState {
    /// Reading the first page.
    Loading,
    /// Read, and the flow has never run.
    Empty,
    /// A read failed; the runs already read stay.
    Error(ApiErrorKind),
    /// Runs to show.
    Rows,
}

impl RunsState {
    /// The sentence for a state without rows.
    #[must_use]
    pub fn reason(self) -> Option<DisplayText> {
        match self {
            Self::Loading => Some(DisplayText::fixed_sentence("Reading the runs\u{2026}")),
            Self::Empty => Some(DisplayText::fixed_sentence(
                "Nothing has run yet. When this flow runs, each run is listed here with its result and what each step did. You can try a flow that is on with a dry run.",
            )),
            Self::Error(kind) => Some(DisplayText::fixed_sentence(kind.sentence())),
            Self::Rows => None,
        }
    }
}

/// The runs of one flow: the rows read so far, bounded by [`RUN_MEMORY_CAP`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunsModel {
    flow: FlowId,
    rows: Vec<RunRow>,
    next: Option<Cursor>,
    loaded: bool,
    error: Option<ApiErrorKind>,
    capped: bool,
}

impl RunsModel {
    fn new(flow: FlowId) -> Self {
        Self {
            flow,
            rows: Vec::new(),
            next: None,
            loaded: false,
            error: None,
            capped: false,
        }
    }

    /// The flow it belongs to.
    #[must_use]
    pub const fn flow(&self) -> &FlowId {
        &self.flow
    }

    /// The runs read so far, newest first (never more than [`RUN_MEMORY_CAP`]).
    #[must_use]
    pub fn rows(&self) -> &[RunRow] {
        &self.rows
    }

    /// Where the next page starts. `None` when there is none, and also at the memory cap.
    #[must_use]
    pub const fn next(&self) -> Option<&Cursor> {
        self.next.as_ref()
    }

    /// Whether older runs exist that are not loaded because of the memory cap.
    #[must_use]
    pub const fn capped(&self) -> bool {
        self.capped
    }

    /// Whether the list is as long as the service lists a flow's runs and has no next page: there may
    /// be older runs the service does not list, and the screen says so ([`RUNS_WINDOW`]).
    #[must_use]
    pub fn window_reached(&self) -> bool {
        self.rows.len() >= SERVICE_RUN_WINDOW && self.next.is_none() && !self.capped
    }

    /// Which state to draw.
    #[must_use]
    pub fn state(&self) -> RunsState {
        match (self.error, self.rows.is_empty(), self.loaded) {
            (Some(kind), _, _) => RunsState::Error(kind),
            (None, true, false) => RunsState::Loading,
            (None, true, true) => RunsState::Empty,
            (None, false, _) => RunsState::Rows,
        }
    }

    fn enforce_cap(&mut self) {
        if self.rows.len() > RUN_MEMORY_CAP {
            self.rows.truncate(RUN_MEMORY_CAP);
            self.capped = true;
            self.next = None;
        } else if self.rows.len() == RUN_MEMORY_CAP && self.next.is_some() {
            self.capped = true;
            self.next = None;
        }
    }

    fn apply_first(&mut self, result: Result<Page<RunRow>, ApiError>) {
        match result {
            Ok(page) => {
                self.rows = page.items().to_vec();
                self.next = page.next.clone();
                self.capped = false;
                self.error = None;
                self.loaded = true;
                self.enforce_cap();
            }
            Err(error) => {
                self.error = Some(error.kind);
                self.loaded = true;
            }
        }
    }

    /// A periodic read of the first page. The rows of the page replace the ones already known (a
    /// run may have ended), and the rows that are new go on top. When no row of the page is known,
    /// runs came in faster than the page is long and a gap would show, so the list starts again from
    /// this page. A failed read changes nothing.
    fn apply_refresh(&mut self, result: Result<Page<RunRow>, ApiError>) {
        let Ok(page) = result else {
            return;
        };
        if self.rows.is_empty() || self.error.is_some() {
            self.apply_first(Ok(page));
            return;
        }
        let fresh = page.items();
        let Some(overlap) = fresh
            .iter()
            .position(|row| self.rows.iter().any(|r| r.id == row.id))
        else {
            self.apply_first(Ok(page));
            return;
        };
        for row in fresh {
            if let Some(slot) = self.rows.iter_mut().find(|r| r.id == row.id) {
                *slot = row.clone();
            }
        }
        let mut merged: Vec<RunRow> = fresh[..overlap].to_vec();
        merged.append(&mut self.rows);
        self.rows = merged;
        self.enforce_cap();
    }

    /// An older page that was asked for with `requested`: added only if the list still waits for
    /// that very page.
    fn apply_more(&mut self, requested: &Cursor, result: Result<Page<RunRow>, ApiError>) {
        if self.next.as_ref() != Some(requested) {
            return;
        }
        match result {
            Ok(page) => {
                for row in page.items() {
                    if !self.rows.iter().any(|r| r.id == row.id) {
                        self.rows.push(row.clone());
                    }
                }
                self.next = page.next.clone();
                self.error = None;
                self.enforce_cap();
            }
            Err(error) => self.error = Some(error.kind),
        }
    }
}

// ---- one run in detail -------------------------------------------------------------------------

/// What the screen says about the open run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenRun {
    /// The run's line in the list (the trigger, the times, the failure code).
    pub row: RunRow,
    /// Its steps, batches and wait, once read.
    pub detail: Option<RunDetail>,
    /// A read failed and nothing was read before.
    pub error: Option<ApiErrorKind>,
    /// A read failed after one succeeded: what shows may be out of date.
    pub stale: bool,
}

impl OpenRun {
    fn new(row: RunRow) -> Self {
        Self {
            row,
            detail: None,
            error: None,
            stale: false,
        }
    }

    /// The state to show: the detail's when it has been read (it is the newer), else the list's.
    #[must_use]
    pub fn state(&self) -> RunState {
        self.detail.as_ref().map_or(self.row.state, |d| d.state)
    }

    /// The change counter of the last answer.
    #[must_use]
    pub fn seq(&self) -> Option<u64> {
        self.detail.as_ref().map(|d| d.seq)
    }

    /// The change counter to read with, or `None` to read the whole run. A run that works is read
    /// whole every time: the service's counter moves when the run changes state, not when a step
    /// finishes or tries again, so a read "since" it would show no step progress. A run that waits or
    /// was interrupted changes only from outside, and its counter is enough.
    #[must_use]
    pub fn watch_since(&self) -> Option<u64> {
        watch_since(self.state(), self.seq())
    }

    /// How long until the next read, or `None` when the run is over (or could not be read).
    #[must_use]
    pub fn next_watch(&self) -> Option<Duration> {
        if self.error.is_some() {
            return None;
        }
        match self.state() {
            RunState::Queued | RunState::Running | RunState::Unknown => Some(WATCH_ACTIVE),
            RunState::AwaitingConfirmation | RunState::Interrupted => Some(WATCH_WAITING),
            RunState::Succeeded | RunState::Failed | RunState::Cancelled | RunState::TimedOut => {
                None
            }
        }
    }
}

/// The change counter a read of a run in `state` asks since (see [`OpenRun::watch_since`]).
#[must_use]
pub const fn watch_since(state: RunState, seq: Option<u64>) -> Option<u64> {
    match state {
        RunState::Queued | RunState::Running | RunState::Unknown => None,
        _ => seq,
    }
}

// ---- the dry run -------------------------------------------------------------------------------

/// Why a dry run did not start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DryFailure {
    /// The flow is switched off; the service does not dry-run it.
    FlowOff,
    /// The call went out and its answer did not come back: the run may exist.
    Unconfirmed,
    /// Another failure, with the fixed sentence of its kind.
    Other(ApiErrorKind),
}

impl DryFailure {
    /// The sentence for the failure.
    #[must_use]
    pub const fn sentence(self) -> &'static str {
        match self {
            Self::FlowOff => {
                "This flow is switched off, and the background service does not dry-run a flow that is off. Switch it on in the Flows tab, then try again."
            }
            Self::Unconfirmed => {
                "Reyin could not confirm that the dry run started. Look in the run list before you try again."
            }
            Self::Other(kind) => kind.sentence(),
        }
    }

    fn of(error: &ApiError) -> Self {
        if error.code == Some(CODE_FLOW_OFF) {
            Self::FlowOff
        } else if error.kind == ApiErrorKind::UnknownOutcome {
            Self::Unconfirmed
        } else {
            Self::Other(error.kind)
        }
    }
}

/// Where the dry run panel stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DryPhase {
    /// The panel is closed.
    Closed,
    /// Waiting for a sample and a press of Run.
    Input,
    /// The call is on its way.
    Starting,
    /// The run exists and is read until it ends.
    Watching,
    /// The run ended.
    Finished,
    /// The run did not end within [`DRY_MAX_WATCHES`] reads: it is in the run list.
    Stalled,
    /// It did not start.
    Failed(DryFailure),
}

/// The dry run panel of the chosen flow.
#[derive(Clone, PartialEq, Eq)]
pub struct DryModel {
    phase: DryPhase,
    sample: String,
    problem: Option<PayloadError>,
    run: Option<RunId>,
    state: RunState,
    detail: Option<RunDetail>,
    seq: u64,
    watches: u32,
    stale: bool,
}

/// A `Debug` that never prints the sample: its length only (the screen's state is printed by tests
/// and by anything that formats a model, and a person's message must not come out of it).
impl std::fmt::Debug for DryModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DryModel")
            .field("phase", &self.phase)
            .field("sample_bytes", &self.sample.len())
            .field("problem", &self.problem)
            .field("run", &self.run)
            .field("state", &self.state)
            .field("detail", &self.detail)
            .field("seq", &self.seq)
            .field("watches", &self.watches)
            .field("stale", &self.stale)
            .finish()
    }
}

impl DryModel {
    const fn closed() -> Self {
        Self {
            phase: DryPhase::Closed,
            sample: String::new(),
            problem: None,
            run: None,
            state: RunState::Queued,
            detail: None,
            seq: 0,
            watches: 0,
            stale: false,
        }
    }

    /// Where the panel stands.
    #[must_use]
    pub const fn phase(&self) -> DryPhase {
        self.phase
    }

    /// Why the typed sample cannot be used, if it cannot.
    #[must_use]
    pub const fn problem(&self) -> Option<PayloadError> {
        self.problem
    }

    /// The text typed so far (empty once a run was started).
    #[must_use]
    pub fn sample(&self) -> &str {
        &self.sample
    }

    /// The state of the dry run: the detail's when it has been read.
    #[must_use]
    pub fn state(&self) -> RunState {
        self.detail.as_ref().map_or(self.state, |d| d.state)
    }

    /// The steps and states of the dry run, once read.
    #[must_use]
    pub const fn detail(&self) -> Option<&RunDetail> {
        self.detail.as_ref()
    }

    /// A read failed after one succeeded: what shows may be out of date.
    #[must_use]
    pub const fn stale(&self) -> bool {
        self.stale
    }

    /// How long until the next read, or `None` when nothing is to be read.
    #[must_use]
    pub const fn next_watch(&self) -> Option<Duration> {
        match self.phase {
            DryPhase::Watching => Some(WATCH_DRY),
            _ => None,
        }
    }

    /// Keep what was typed, at most one byte more than a sample may have (enough to say it is too
    /// long, never an unbounded paste).
    fn set_sample(&mut self, text: &str) {
        let keep = SamplePayload::MAX_BYTES + 1;
        let mut end = text.len().min(keep);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        self.sample.clear();
        self.sample.push_str(&text[..end]);
        self.problem = None;
    }
}

/// A dry run to start: the flow and the sample (taken out of the model).
#[derive(Debug)]
pub struct DryRequest {
    /// The flow.
    pub flow: FlowId,
    /// The sample, if one was typed.
    pub payload: Option<SamplePayload>,
    /// The count to hand back with the answer.
    pub generation: u64,
}

// ---- the screen --------------------------------------------------------------------------------

/// Where the first read of the flows stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Loading,
    Loaded,
    Failed(ApiErrorKind),
}

/// The Run history screen: the flows, the chosen flow's runs, the open run and the dry run.
#[derive(Clone, Debug)]
pub struct HistoryModel {
    phase: Phase,
    flows: Vec<FlowChoice>,
    next: Option<Cursor>,
    selected: Option<FlowId>,
    runs: Option<RunsModel>,
    open: Option<OpenRun>,
    dry: DryModel,
    /// Counts the reads of the flow list from the start.
    list_generation: u64,
    /// Counts the reads that replace the runs shown: a flow chosen, the list read again.
    runs_generation: u64,
    /// Counts the runs opened and closed.
    open_generation: u64,
    /// Counts the dry runs opened, started and closed.
    dry_generation: u64,
    auto_choose_tried: bool,
}

impl Default for HistoryModel {
    fn default() -> Self {
        Self::new()
    }
}

impl HistoryModel {
    /// A model that is about to read.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            phase: Phase::Loading,
            flows: Vec::new(),
            next: None,
            selected: None,
            runs: None,
            open: None,
            dry: DryModel::closed(),
            list_generation: 0,
            runs_generation: 0,
            open_generation: 0,
            dry_generation: 0,
            auto_choose_tried: false,
        }
    }

    /// The count of the flow list: ask a read under it and hand it back.
    #[must_use]
    pub const fn list_generation(&self) -> u64 {
        self.list_generation
    }

    /// The count of the runs shown.
    #[must_use]
    pub const fn runs_generation(&self) -> u64 {
        self.runs_generation
    }

    /// The count of the open run.
    #[must_use]
    pub const fn open_generation(&self) -> u64 {
        self.open_generation
    }

    /// The count of the dry run.
    #[must_use]
    pub const fn dry_generation(&self) -> u64 {
        self.dry_generation
    }

    /// Which state of the chooser to draw. A transport error hides it; any other keeps what was read.
    #[must_use]
    pub fn state(&self) -> HistoryState {
        match self.phase {
            Phase::Failed(ApiErrorKind::Transport) => HistoryState::Offline,
            Phase::Failed(kind) => HistoryState::ErrorReading(kind),
            Phase::Loading => HistoryState::Loading,
            Phase::Loaded if self.flows.is_empty() => HistoryState::Empty,
            Phase::Loaded => HistoryState::List,
        }
    }

    /// The flows to choose from.
    #[must_use]
    pub fn flows(&self) -> &[FlowChoice] {
        &self.flows
    }

    /// Where the next page of flows starts.
    #[must_use]
    pub const fn next_flows(&self) -> Option<&Cursor> {
        self.next.as_ref()
    }

    /// The chosen flow.
    #[must_use]
    pub fn chosen(&self) -> Option<&FlowChoice> {
        let id = self.selected.as_ref()?;
        self.flows.iter().find(|f| &f.id == id)
    }

    /// The chosen flow's id.
    #[must_use]
    pub const fn selected(&self) -> Option<&FlowId> {
        self.selected.as_ref()
    }

    /// The runs of the chosen flow.
    #[must_use]
    pub const fn runs(&self) -> Option<&RunsModel> {
        self.runs.as_ref()
    }

    /// The open run.
    #[must_use]
    pub const fn open(&self) -> Option<&OpenRun> {
        self.open.as_ref()
    }

    /// The dry run panel.
    #[must_use]
    pub const fn dry(&self) -> &DryModel {
        &self.dry
    }

    // -- the flow list

    /// A read of the flows from the start is about to go out. With `reset` the flows, the chosen
    /// flow, the open run and the dry run are dropped (the screen starts again).
    pub fn begin_read(&mut self, reset: bool) {
        if reset {
            self.flows.clear();
            self.next = None;
            self.list_generation += 1;
            self.runs_generation += 1;
            self.open_generation += 1;
            self.dry_generation += 1;
            self.dry = DryModel::closed();
            self.open = None;
            if let Some(flow) = self.selected.clone() {
                self.runs = Some(RunsModel::new(flow));
            }
        }
        self.phase = Phase::Loading;
    }

    /// A page of flows came, asked for under `generation`.
    pub fn apply_flows(&mut self, generation: u64, page: &Page<FlowRow>) {
        if generation != self.list_generation {
            return;
        }
        self.next = page.next.clone();
        for choice in page.items().iter().filter_map(FlowChoice::of) {
            if !self.flows.iter().any(|f| f.id == choice.id) {
                self.flows.push(choice);
            }
        }
        self.phase = Phase::Loaded;
    }

    /// A read of the flows failed (under `generation`). What was read stays.
    pub fn fail(&mut self, generation: u64, error: &ApiError) {
        if generation == self.list_generation {
            self.phase = Phase::Failed(error.kind);
        }
    }

    /// If exactly one flow is listed and nothing is chosen, choose it, once (the person has no
    /// choice to make). The flow is returned so the screen reads its runs.
    pub fn auto_choose(&mut self) -> Option<FlowId> {
        if self.auto_choose_tried || self.selected.is_some() || self.state() != HistoryState::List {
            return None;
        }
        self.auto_choose_tried = true;
        match (self.flows.as_slice(), self.next.is_none()) {
            ([only], true) => {
                let id = only.id.clone();
                self.choose(&id).then_some(id)
            }
            _ => None,
        }
    }

    /// Drop the chosen flow when it is no longer listed (after a read from the start).
    pub fn close_if_gone(&mut self) {
        if let Some(id) = self.selected.clone()
            && !self.flows.iter().any(|f| f.id == id)
        {
            self.selected = None;
            self.runs = None;
            self.open = None;
            self.dry = DryModel::closed();
            self.runs_generation += 1;
            self.open_generation += 1;
            self.dry_generation += 1;
        }
    }

    // -- the runs

    /// Choose a flow: its runs are read from the start, and the open run and the dry run (which
    /// belonged to the flow before) are closed. `false` when the flow is not listed.
    pub fn choose(&mut self, id: &FlowId) -> bool {
        if !self.flows.iter().any(|f| &f.id == id) {
            return false;
        }
        if self.selected.as_ref() == Some(id) {
            return true;
        }
        self.selected = Some(id.clone());
        self.runs = Some(RunsModel::new(id.clone()));
        self.runs_generation += 1;
        self.open = None;
        self.open_generation += 1;
        self.dry = DryModel::closed();
        self.dry_generation += 1;
        true
    }

    /// Whether `id` is the chosen flow.
    #[must_use]
    pub fn is_chosen(&self, id: &FlowId) -> bool {
        self.selected.as_ref() == Some(id)
    }

    /// Start the chosen flow's runs again from the newest (the screen reads the first page).
    pub fn restart_runs(&mut self) {
        if let Some(flow) = self.selected.clone() {
            self.runs = Some(RunsModel::new(flow));
            self.runs_generation += 1;
        }
    }

    /// The first page of `flow`'s runs, asked for under `generation`.
    pub fn apply_runs_first(
        &mut self,
        flow: &FlowId,
        generation: u64,
        result: Result<Page<RunRow>, ApiError>,
    ) {
        if generation != self.runs_generation {
            return;
        }
        if let Some(runs) = self.runs.as_mut().filter(|r| r.flow() == flow) {
            runs.apply_first(result);
        }
    }

    /// A periodic read of the first page.
    pub fn apply_runs_refresh(
        &mut self,
        flow: &FlowId,
        generation: u64,
        result: Result<Page<RunRow>, ApiError>,
    ) {
        if generation != self.runs_generation {
            return;
        }
        if let Some(runs) = self.runs.as_mut().filter(|r| r.flow() == flow) {
            runs.apply_refresh(result);
        }
    }

    /// An older page asked for with `requested`.
    pub fn apply_runs_more(
        &mut self,
        flow: &FlowId,
        generation: u64,
        requested: &Cursor,
        result: Result<Page<RunRow>, ApiError>,
    ) {
        if generation != self.runs_generation {
            return;
        }
        if let Some(runs) = self.runs.as_mut().filter(|r| r.flow() == flow) {
            runs.apply_more(requested, result);
        }
    }

    // -- the open run

    /// Open the run `id` of the chosen flow. `false` when it is not in the list.
    pub fn open_run(&mut self, id: &RunId) -> bool {
        let Some(row) = self
            .runs
            .as_ref()
            .and_then(|r| r.rows().iter().find(|row| &row.id == id))
            .cloned()
        else {
            return false;
        };
        self.open = Some(OpenRun::new(row));
        self.open_generation += 1;
        true
    }

    /// Whether `id` is the open run.
    #[must_use]
    pub fn is_open(&self, id: &RunId) -> bool {
        self.open.as_ref().is_some_and(|o| &o.row.id == id)
    }

    /// Close the run.
    pub fn close_run(&mut self) {
        if self.open.take().is_some() {
            self.open_generation += 1;
        }
    }

    /// The first read of the open run's detail, asked for under `generation`.
    pub fn apply_detail(
        &mut self,
        run: &RunId,
        generation: u64,
        result: Result<RunDetail, ApiError>,
    ) {
        if generation != self.open_generation {
            return;
        }
        let Some(open) = self.open.as_mut().filter(|o| &o.row.id == run) else {
            return;
        };
        match result {
            Ok(detail) => {
                open.detail = Some(detail);
                open.error = None;
                open.stale = false;
            }
            Err(error) => {
                if open.detail.is_some() {
                    open.stale = true;
                } else {
                    open.error = Some(error.kind);
                }
            }
        }
    }

    /// A watch of the open run, asked for under `generation`.
    pub fn apply_watch(
        &mut self,
        run: &RunId,
        generation: u64,
        result: Result<RunWatch, ApiError>,
    ) {
        match result {
            Ok(RunWatch::Changed(detail)) => self.apply_detail(run, generation, Ok(detail)),
            Ok(RunWatch::Unchanged) => {
                if generation == self.open_generation
                    && let Some(open) = self.open.as_mut().filter(|o| &o.row.id == run)
                {
                    open.stale = false;
                }
            }
            Err(error) => self.apply_detail(run, generation, Err(error)),
        }
    }

    // -- the dry run

    /// Open the dry run panel for the chosen flow. A flow that is off shows its reason instead of
    /// the sample field. `false` when no flow is chosen.
    pub fn open_dry(&mut self) -> bool {
        let Some(enabled) = self.chosen().map(|f| f.enabled) else {
            return false;
        };
        self.dry = DryModel::closed();
        self.dry.phase = if enabled {
            DryPhase::Input
        } else {
            DryPhase::Failed(DryFailure::FlowOff)
        };
        self.dry_generation += 1;
        true
    }

    /// Close the panel and forget the sample and the result.
    pub fn close_dry(&mut self) {
        if self.dry.phase != DryPhase::Closed {
            self.dry = DryModel::closed();
            self.dry_generation += 1;
        }
    }

    /// The sample text changed (only while the panel waits for it).
    pub fn edit_sample(&mut self, text: &str) {
        if self.dry.phase == DryPhase::Input {
            self.dry.set_sample(text);
        }
    }

    /// Go back to the sample field after a dry run did not start (a flow that is off stays off).
    pub fn edit_again(&mut self) {
        if matches!(self.dry.phase, DryPhase::Failed(f) if f != DryFailure::FlowOff) {
            self.dry = DryModel::closed();
            self.dry.phase = DryPhase::Input;
            self.dry_generation += 1;
        }
    }

    /// Press Run: check the sample, **clear it**, and hand back the request. A sample that cannot
    /// be used stays in the field with its problem, and nothing is sent. Pressed twice, the second
    /// press finds the panel no longer waiting and returns nothing (one run per press).
    pub fn submit_dry(&mut self) -> Option<DryRequest> {
        if self.dry.phase != DryPhase::Input {
            return None;
        }
        let flow = self.selected.clone()?;
        let checked = SamplePayload::check(&self.dry.sample);
        let payload = match checked {
            Ok(payload) => payload,
            Err(problem) => {
                self.dry.problem = Some(problem);
                return None;
            }
        };
        // Whatever happens next, the text that was typed is gone.
        self.dry.sample = String::new();
        self.dry.problem = None;
        self.dry.phase = DryPhase::Starting;
        self.dry_generation += 1;
        Some(DryRequest {
            flow,
            payload,
            generation: self.dry_generation,
        })
    }

    /// The answer to a dry run's start, under the count the request carried.
    pub fn apply_dry_start(&mut self, generation: u64, result: Result<RunStart, ApiError>) {
        if generation != self.dry_generation || self.dry.phase != DryPhase::Starting {
            return;
        }
        match result {
            Ok(start) => {
                self.dry.run = Some(start.run);
                self.dry.state = start.state;
                self.dry.seq = start.seq;
                self.dry.watches = 0;
                self.dry.phase = DryPhase::Watching;
            }
            Err(error) => self.dry.phase = DryPhase::Failed(DryFailure::of(&error)),
        }
    }

    /// The dry run's id and the change counter to read with (`None`: read the whole run, as for an
    /// open run that works), while it is watched.
    #[must_use]
    pub fn dry_watch(&self) -> Option<(RunId, Option<u64>)> {
        (self.dry.phase == DryPhase::Watching)
            .then(|| {
                let since = watch_since(self.dry.state(), Some(self.dry.seq));
                self.dry.run.clone().map(|run| (run, since))
            })
            .flatten()
    }

    /// A read of the dry run, under `generation`.
    pub fn apply_dry_watch(
        &mut self,
        generation: u64,
        run: &RunId,
        result: Result<RunWatch, ApiError>,
    ) {
        if generation != self.dry_generation
            || self.dry.phase != DryPhase::Watching
            || self.dry.run.as_ref() != Some(run)
        {
            return;
        }
        self.dry.watches += 1;
        match result {
            Ok(RunWatch::Changed(detail)) => {
                self.dry.seq = detail.seq;
                self.dry.stale = false;
                self.dry.detail = Some(detail);
            }
            Ok(RunWatch::Unchanged) => self.dry.stale = false,
            Err(_) => self.dry.stale = true,
        }
        if is_finished(self.dry.state()) && self.dry.detail.is_some() {
            self.dry.phase = DryPhase::Finished;
        } else if self.dry.watches >= DRY_MAX_WATCHES {
            self.dry.phase = DryPhase::Stalled;
        }
    }
}

/// Where the arrow keys move between the rows (the same rule as the flow list).
#[must_use]
pub fn row_step(len: usize, current: usize, key: &str) -> Option<usize> {
    super::model::row_step(len, current, key)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::super::history::{Awaiting, BatchRow, RunParts, StepRow};
    use super::*;
    use crate::screens::api::PageRequest;

    fn flow(id: &str) -> FlowId {
        FlowId::new(id.to_owned())
    }

    fn run_id(id: &str) -> RunId {
        RunId::new(id.to_owned())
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

    fn runs_page(rows: Vec<RunRow>, next: Option<&str>) -> Page<RunRow> {
        Page::new(
            rows,
            PageRequest::control(100),
            next.map(|n| Cursor::new(n.to_owned())),
            None,
        )
    }

    fn flows_page(flows: Vec<FlowRow>) -> Page<FlowRow> {
        Page::new(flows, PageRequest::control(100), None, None)
    }

    fn detail(state: RunState, seq: u64) -> RunDetail {
        RunDetail::new(
            state,
            seq,
            vec![StepRow::from_parts("a", "succeeded", 1, None)],
            vec![BatchRow::from_parts("b1", "completed")],
            None,
        )
    }

    /// A model that has read `flows`.
    fn with_flows(flows: Vec<FlowRow>) -> HistoryModel {
        let mut m = HistoryModel::new();
        m.begin_read(true);
        let g = m.list_generation();
        m.apply_flows(g, &flows_page(flows));
        m
    }

    fn two_flows() -> Vec<FlowRow> {
        vec![
            FlowRow::basic("on", "On flow", true),
            FlowRow::basic("off", "Off flow", false),
        ]
    }

    /// A model with `on` chosen and `rows` read.
    fn with_runs(rows: Vec<RunRow>) -> HistoryModel {
        let mut m = with_flows(two_flows());
        assert!(m.choose(&flow("on")));
        let g = m.runs_generation();
        m.apply_runs_first(&flow("on"), g, Ok(runs_page(rows, None)));
        m
    }

    #[test]
    fn the_chooser_has_its_states() {
        let mut m = HistoryModel::new();
        assert_eq!(m.state(), HistoryState::Loading);
        m.begin_read(true);
        let g = m.list_generation();
        m.apply_flows(g, &flows_page(vec![]));
        assert_eq!(m.state(), HistoryState::Empty);
        m.begin_read(true);
        let g = m.list_generation();
        m.fail(g, &ApiError::new(ApiErrorKind::Busy));
        assert_eq!(m.state(), HistoryState::ErrorReading(ApiErrorKind::Busy));
        m.fail(m.list_generation(), &ApiError::new(ApiErrorKind::Transport));
        assert_eq!(m.state(), HistoryState::Offline);
        let m = with_flows(two_flows());
        assert_eq!(m.state(), HistoryState::List);
        for state in [
            HistoryState::Loading,
            HistoryState::Empty,
            HistoryState::Offline,
            HistoryState::List,
            HistoryState::ErrorReading(ApiErrorKind::Limit),
        ] {
            assert!(!state.reason().is_empty());
        }
        assert!(HistoryState::Loading.action().is_none());
        assert_eq!(HistoryState::Offline.action().unwrap().label, "Check again");
        assert_eq!(
            HistoryState::ErrorReading(ApiErrorKind::Busy)
                .action()
                .unwrap()
                .label,
            "Try again"
        );
    }

    #[test]
    fn a_flow_held_as_an_import_has_no_history_and_is_not_listed() {
        let mut held = FlowRow::basic("held", "Held", false);
        held.state = FlowState::ImportedInactive;
        let m = with_flows(vec![FlowRow::basic("a", "A", true), held]);
        assert_eq!(m.flows().len(), 1);
        assert_eq!(m.flows()[0].id, flow("a"));
    }

    #[test]
    fn the_only_flow_is_chosen_once() {
        let mut m = with_flows(vec![FlowRow::basic("a", "A", true)]);
        assert_eq!(m.auto_choose(), Some(flow("a")));
        assert!(m.is_chosen(&flow("a")));
        // Once: a person who closes nothing cannot be surprised again.
        assert_eq!(m.auto_choose(), None);
        // Two flows: the person chooses.
        let mut two = with_flows(two_flows());
        assert_eq!(two.auto_choose(), None);
        assert!(two.selected().is_none());
    }

    #[test]
    fn choosing_a_flow_closes_the_open_run_and_the_dry_run() {
        let mut m = with_runs(vec![row(1, "succeeded")]);
        assert!(m.open_run(&run_id("run-1")));
        assert!(m.open_dry());
        assert!(m.choose(&flow("off")));
        assert!(m.open().is_none());
        assert_eq!(m.dry().phase(), DryPhase::Closed);
        assert_eq!(m.runs().unwrap().state(), RunsState::Loading);
        // A flow that is not listed cannot be chosen; choosing the chosen one changes nothing.
        assert!(!m.choose(&flow("nothing")));
        let g = m.runs_generation();
        assert!(m.choose(&flow("off")));
        assert_eq!(m.runs_generation(), g);
    }

    #[test]
    fn the_runs_have_their_states() {
        let mut m = with_flows(two_flows());
        m.choose(&flow("on"));
        assert_eq!(m.runs().unwrap().state(), RunsState::Loading);
        let g = m.runs_generation();
        m.apply_runs_first(&flow("on"), g, Ok(runs_page(vec![], None)));
        assert_eq!(m.runs().unwrap().state(), RunsState::Empty);
        m.restart_runs();
        let g = m.runs_generation();
        m.apply_runs_first(&flow("on"), g, Err(ApiError::new(ApiErrorKind::Busy)));
        assert_eq!(
            m.runs().unwrap().state(),
            RunsState::Error(ApiErrorKind::Busy)
        );
        m.restart_runs();
        let g = m.runs_generation();
        m.apply_runs_first(&flow("on"), g, Ok(runs_page(vec![row(1, "failed")], None)));
        assert_eq!(m.runs().unwrap().state(), RunsState::Rows);
        for state in [
            RunsState::Loading,
            RunsState::Empty,
            RunsState::Error(ApiErrorKind::Limit),
        ] {
            assert!(state.reason().is_some());
        }
        assert!(RunsState::Rows.reason().is_none());
    }

    #[test]
    fn a_stale_runs_answer_is_dropped() {
        let mut m = with_flows(two_flows());
        m.choose(&flow("on"));
        let old = m.runs_generation();
        // The person chose another flow before the first answer came.
        m.choose(&flow("off"));
        m.apply_runs_first(
            &flow("on"),
            old,
            Ok(runs_page(vec![row(1, "failed")], None)),
        );
        assert_eq!(m.runs().unwrap().state(), RunsState::Loading);
        // An answer under the current count but for another flow is dropped too.
        let now = m.runs_generation();
        m.apply_runs_first(
            &flow("on"),
            now,
            Ok(runs_page(vec![row(1, "failed")], None)),
        );
        assert!(m.runs().unwrap().rows().is_empty());
        m.apply_runs_first(
            &flow("off"),
            now,
            Ok(runs_page(vec![row(2, "failed")], None)),
        );
        assert_eq!(m.runs().unwrap().rows().len(), 1);
        // A refresh and a page asked for before a reload are dropped.
        m.restart_runs();
        m.apply_runs_refresh(
            &flow("off"),
            now,
            Ok(runs_page(vec![row(3, "failed")], None)),
        );
        assert!(m.runs().unwrap().rows().is_empty());
        // A flow list that left before a reset is dropped.
        let old_list = m.list_generation();
        m.begin_read(true);
        m.apply_flows(old_list, &flows_page(two_flows()));
        assert!(m.flows().is_empty());
        m.fail(old_list, &ApiError::new(ApiErrorKind::Busy));
        assert_eq!(m.state(), HistoryState::Loading);
    }

    #[test]
    fn a_stale_answer_for_the_same_flow_or_run_is_dropped_by_the_count_alone() {
        // The same flow read again from the start: the first read's answer is older, and only the
        // count tells it from the fresh one (the flow is the same).
        let mut m = with_flows(two_flows());
        m.choose(&flow("on"));
        let old = m.runs_generation();
        m.restart_runs();
        assert!(m.runs_generation() > old);
        m.apply_runs_first(
            &flow("on"),
            old,
            Ok(runs_page(vec![row(1, "failed")], None)),
        );
        assert_eq!(m.runs().unwrap().state(), RunsState::Loading);
        m.apply_runs_refresh(
            &flow("on"),
            old,
            Ok(runs_page(vec![row(1, "failed")], None)),
        );
        assert_eq!(m.runs().unwrap().state(), RunsState::Loading);
        // The same run closed and opened again: the first read's detail is older.
        let mut m = with_runs(vec![row(1, "running")]);
        m.open_run(&run_id("run-1"));
        let old = m.open_generation();
        m.close_run();
        m.open_run(&run_id("run-1"));
        m.apply_detail(&run_id("run-1"), old, Ok(detail(RunState::Succeeded, 9)));
        assert!(m.open().unwrap().detail.is_none());
        m.apply_watch(
            &run_id("run-1"),
            old,
            Ok(RunWatch::Changed(detail(RunState::Succeeded, 9))),
        );
        assert!(m.open().unwrap().detail.is_none());
    }

    #[test]
    fn a_model_and_an_action_never_debug_print_the_sample() {
        let canary = "{\"customer\":\"CANARY-name-7731\"}";
        let mut m = with_flows(two_flows());
        m.choose(&flow("on"));
        m.open_dry();
        m.edit_sample(canary);
        let action = HistoryAction::EditSample(canary.to_owned());
        let shown = format!("{m:?} {:?} {action:?} {:?}", m.dry(), [&action]);
        assert!(
            !shown.contains("CANARY") && !shown.contains("customer"),
            "{shown}"
        );
        assert!(
            shown.contains("EditSample(") && shown.contains("sample_bytes"),
            "{shown}"
        );
        // After Run the request holds it as a SamplePayload, which also hides it.
        let request = m.submit_dry().unwrap();
        let shown = format!("{m:?} {request:?}");
        assert!(!shown.contains("CANARY"), "{shown}");
    }

    #[test]
    fn the_service_run_window_is_said_when_a_list_is_as_long_as_it() {
        assert_eq!(SERVICE_RUN_WINDOW, 200);
        assert!(RUNS_WINDOW.contains(&SERVICE_RUN_WINDOW.to_string()));
        let window = |count: u64, next: Option<&str>| {
            let mut m = with_flows(two_flows());
            m.choose(&flow("on"));
            let g = m.runs_generation();
            let rows: Vec<RunRow> = (0..count).map(|n| row(n, "succeeded")).collect();
            let page = Page::new(
                rows,
                PageRequest::new(5_000, 5_000),
                next.map(|n| Cursor::new(n.to_owned())),
                None,
            );
            m.apply_runs_first(&flow("on"), g, Ok(page));
            m.runs().unwrap().window_reached()
        };
        assert!(window(200, None));
        assert!(!window(199, None));
        assert!(
            !window(200, Some("more")),
            "a next page means the list goes on"
        );
        assert!(!window(0, None));
    }

    #[test]
    fn a_working_run_is_read_whole_and_a_waiting_one_by_counter() {
        for (state, since) in [
            (RunState::Queued, None),
            (RunState::Running, None),
            (RunState::Unknown, None),
            (RunState::AwaitingConfirmation, Some(4)),
            (RunState::Interrupted, Some(4)),
            (RunState::Succeeded, Some(4)),
        ] {
            let mut m = with_runs(vec![row(1, "queued")]);
            m.open_run(&run_id("run-1"));
            let g = m.open_generation();
            m.apply_detail(&run_id("run-1"), g, Ok(detail(state, 4)));
            assert_eq!(m.open().unwrap().watch_since(), since, "{state:?}");
        }
        // The dry run too: whole while it works, so steps show as they finish.
        let mut m = with_flows(two_flows());
        m.choose(&flow("on"));
        m.open_dry();
        let g = m.submit_dry().unwrap().generation;
        m.apply_dry_start(
            g,
            Ok(RunStart {
                run: run_id("d"),
                state: RunState::Queued,
                seq: 1,
            }),
        );
        assert_eq!(m.dry_watch(), Some((run_id("d"), None)));
        m.apply_dry_watch(
            g,
            &run_id("d"),
            Ok(RunWatch::Changed(detail(RunState::Running, 2))),
        );
        assert_eq!(m.dry_watch(), Some((run_id("d"), None)));
    }

    #[test]
    fn older_pages_are_added_once_and_only_for_the_cursor_they_asked() {
        let mut m = with_flows(two_flows());
        m.choose(&flow("on"));
        let g = m.runs_generation();
        m.apply_runs_first(
            &flow("on"),
            g,
            Ok(runs_page(vec![row(3, "succeeded")], Some("1"))),
        );
        let c1 = Cursor::new("1".to_owned());
        m.apply_runs_more(
            &flow("on"),
            g,
            &c1,
            Ok(runs_page(
                vec![row(2, "succeeded"), row(3, "succeeded")],
                Some("2"),
            )),
        );
        // The duplicate is not added twice.
        assert_eq!(m.runs().unwrap().rows().len(), 2);
        // The same page again (a double press) is dropped: the list waits for "2" now.
        m.apply_runs_more(
            &flow("on"),
            g,
            &c1,
            Ok(runs_page(vec![row(1, "failed")], None)),
        );
        assert_eq!(m.runs().unwrap().rows().len(), 2);
        let c2 = Cursor::new("2".to_owned());
        m.apply_runs_more(&flow("on"), g, &c2, Err(ApiError::new(ApiErrorKind::Busy)));
        assert_eq!(
            m.runs().unwrap().state(),
            RunsState::Error(ApiErrorKind::Busy)
        );
    }

    #[test]
    fn a_refresh_updates_known_runs_and_puts_new_ones_on_top() {
        let mut m = with_runs(vec![row(2, "running"), row(1, "succeeded")]);
        let g = m.runs_generation();
        m.apply_runs_refresh(
            &flow("on"),
            g,
            Ok(runs_page(vec![row(3, "queued"), row(2, "succeeded")], None)),
        );
        let rows = m.runs().unwrap().rows();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].state, RunState::Queued);
        assert_eq!(rows[1].state, RunState::Succeeded);
        // A page with no known run starts the list again from the page (no gap).
        m.apply_runs_refresh(&flow("on"), g, Ok(runs_page(vec![row(9, "queued")], None)));
        assert_eq!(m.runs().unwrap().rows().len(), 1);
        // A failed refresh changes nothing.
        m.apply_runs_refresh(&flow("on"), g, Err(ApiError::new(ApiErrorKind::Busy)));
        assert_eq!(m.runs().unwrap().state(), RunsState::Rows);
    }

    #[test]
    fn the_runs_are_bounded_in_memory() {
        let mut m = with_flows(two_flows());
        m.choose(&flow("on"));
        let g = m.runs_generation();
        let many: Vec<RunRow> = (0..RUN_MEMORY_CAP as u64 + 5)
            .map(|n| row(n, "succeeded"))
            .collect();
        let page = Page::new(
            many,
            PageRequest::new(5_000, 5_000),
            Some(Cursor::new("more".to_owned())),
            None,
        );
        m.apply_runs_first(&flow("on"), g, Ok(page));
        let runs = m.runs().unwrap();
        assert_eq!(runs.rows().len(), RUN_MEMORY_CAP);
        assert!(runs.capped() && runs.next().is_none());
    }

    #[test]
    fn the_open_run_is_read_and_watched() {
        let mut m = with_runs(vec![row(1, "running")]);
        assert!(!m.open_run(&run_id("nope")));
        assert!(m.open_run(&run_id("run-1")));
        assert!(m.is_open(&run_id("run-1")));
        let g = m.open_generation();
        assert_eq!(m.open().unwrap().state(), RunState::Running);
        assert_eq!(m.open().unwrap().next_watch(), Some(WATCH_ACTIVE));
        m.apply_detail(&run_id("run-1"), g, Ok(detail(RunState::Running, 3)));
        assert_eq!(m.open().unwrap().seq(), Some(3));
        // Unchanged keeps it; a change replaces it and the state is the newer one.
        m.apply_watch(&run_id("run-1"), g, Ok(RunWatch::Unchanged));
        assert_eq!(m.open().unwrap().seq(), Some(3));
        m.apply_watch(
            &run_id("run-1"),
            g,
            Ok(RunWatch::Changed(detail(RunState::Succeeded, 4))),
        );
        assert_eq!(m.open().unwrap().state(), RunState::Succeeded);
        assert_eq!(m.open().unwrap().next_watch(), None);
        // A failed watch after a read marks it older; the detail stays.
        m.apply_watch(&run_id("run-1"), g, Err(ApiError::new(ApiErrorKind::Busy)));
        assert!(m.open().unwrap().stale && m.open().unwrap().detail.is_some());
        m.apply_watch(&run_id("run-1"), g, Ok(RunWatch::Unchanged));
        assert!(!m.open().unwrap().stale);
        m.close_run();
        assert!(m.open().is_none());
    }

    #[test]
    fn a_failed_first_read_of_a_run_is_an_error_that_is_not_watched() {
        let mut m = with_runs(vec![row(1, "failed")]);
        m.open_run(&run_id("run-1"));
        let g = m.open_generation();
        m.apply_detail(
            &run_id("run-1"),
            g,
            Err(ApiError::new(ApiErrorKind::NotFound)),
        );
        let open = m.open().unwrap();
        assert_eq!(open.error, Some(ApiErrorKind::NotFound));
        assert_eq!(open.next_watch(), None);
    }

    #[test]
    fn the_watch_pace_follows_the_state() {
        let mut m = with_runs(vec![row(1, "queued")]);
        m.open_run(&run_id("run-1"));
        let g = m.open_generation();
        for (state, wait) in [
            (RunState::Queued, Some(WATCH_ACTIVE)),
            (RunState::Running, Some(WATCH_ACTIVE)),
            (RunState::AwaitingConfirmation, Some(WATCH_WAITING)),
            (RunState::Interrupted, Some(WATCH_WAITING)),
            (RunState::Succeeded, None),
            (RunState::Failed, None),
            (RunState::Cancelled, None),
            (RunState::TimedOut, None),
        ] {
            m.apply_detail(&run_id("run-1"), g, Ok(detail(state, 1)));
            assert_eq!(m.open().unwrap().next_watch(), wait, "{state:?}");
        }
    }

    #[test]
    fn a_stale_detail_is_dropped() {
        let mut m = with_runs(vec![row(1, "succeeded"), row(2, "succeeded")]);
        m.open_run(&run_id("run-1"));
        let old = m.open_generation();
        // The person closed it and opened another before the answer came.
        m.close_run();
        m.open_run(&run_id("run-2"));
        m.apply_detail(&run_id("run-1"), old, Ok(detail(RunState::Succeeded, 9)));
        assert!(m.open().unwrap().detail.is_none());
        // The right count but another run is dropped as well.
        let now = m.open_generation();
        m.apply_detail(&run_id("run-1"), now, Ok(detail(RunState::Succeeded, 9)));
        assert!(m.open().unwrap().detail.is_none());
        m.apply_watch(
            &run_id("run-1"),
            old,
            Ok(RunWatch::Changed(detail(RunState::Failed, 9))),
        );
        assert!(m.open().unwrap().detail.is_none());
        // After the run was closed nothing is applied.
        m.close_run();
        m.apply_detail(
            &run_id("run-2"),
            m.open_generation(),
            Ok(detail(RunState::Failed, 9)),
        );
        assert!(m.open().is_none());
    }

    #[test]
    fn a_reload_closes_the_run_and_the_dry_run() {
        let mut m = with_runs(vec![row(1, "succeeded")]);
        m.open_run(&run_id("run-1"));
        m.open_dry();
        let (o, d) = (m.open_generation(), m.dry_generation());
        m.begin_read(true);
        assert!(m.open().is_none());
        assert_eq!(m.dry().phase(), DryPhase::Closed);
        assert!(m.open_generation() > o && m.dry_generation() > d);
    }

    #[test]
    fn the_chosen_flow_is_dropped_when_it_is_no_longer_listed() {
        let mut m = with_runs(vec![]);
        m.begin_read(true);
        let g = m.list_generation();
        m.apply_flows(
            g,
            &flows_page(vec![
                FlowRow::basic("other", "Other", true),
                FlowRow::basic("x", "X", true),
            ]),
        );
        m.close_if_gone();
        assert!(m.selected().is_none() && m.runs().is_none());
    }

    #[test]
    fn dry_run_refused_for_a_disabled_flow() {
        let mut m = with_flows(two_flows());
        m.choose(&flow("off"));
        assert!(m.open_dry());
        // The reason shows; there is no sample field and nothing can be sent.
        assert_eq!(m.dry().phase(), DryPhase::Failed(DryFailure::FlowOff));
        assert!(m.submit_dry().is_none());
        m.edit_sample("{\"a\":1}");
        assert_eq!(m.dry().sample(), "");
        m.edit_again();
        assert_eq!(m.dry().phase(), DryPhase::Failed(DryFailure::FlowOff));
        assert!(DryFailure::FlowOff.sentence().contains("switched off"));
        // No flow chosen: nothing opens.
        let mut none = with_flows(two_flows());
        assert!(!none.open_dry());
    }

    #[test]
    fn the_sample_is_gone_after_submit() {
        let mut m = with_flows(two_flows());
        m.choose(&flow("on"));
        m.open_dry();
        m.edit_sample("{\"customer\":\"CANARY-name\"}");
        assert_eq!(m.dry().sample(), "{\"customer\":\"CANARY-name\"}");
        let request = m.submit_dry().expect("request");
        assert_eq!(request.flow, flow("on"));
        assert!(request.payload.is_some());
        // Cleared before anything is sent, and in no Debug output of the model.
        assert_eq!(m.dry().sample(), "");
        let shown = format!("{m:?} {request:?}");
        assert!(!shown.contains("CANARY"), "{shown}");
        // A second press finds the panel busy: one run per press.
        assert!(m.submit_dry().is_none());
        // Even when the call fails, the text is not back.
        m.apply_dry_start(request.generation, Err(ApiError::new(ApiErrorKind::Busy)));
        assert_eq!(
            m.dry().phase(),
            DryPhase::Failed(DryFailure::Other(ApiErrorKind::Busy))
        );
        assert_eq!(m.dry().sample(), "");
        m.edit_again();
        assert_eq!(m.dry().phase(), DryPhase::Input);
        assert_eq!(m.dry().sample(), "");
    }

    #[test]
    fn a_sample_that_cannot_be_used_stays_and_sends_nothing() {
        let mut m = with_flows(two_flows());
        m.choose(&flow("on"));
        m.open_dry();
        for (text, problem) in [
            ("{oops", PayloadError::NotJson),
            ("[1]", PayloadError::NotAnObject),
        ] {
            m.edit_sample(text);
            assert!(m.submit_dry().is_none());
            assert_eq!(m.dry().problem(), Some(problem));
            assert_eq!(m.dry().sample(), text);
            assert_eq!(m.dry().phase(), DryPhase::Input);
        }
        // Over 16 KiB: the paste is cut one byte over the limit and refused.
        let huge = format!("{{\"k\":\"{}\"}}", "a".repeat(200_000));
        m.edit_sample(&huge);
        assert_eq!(m.dry().sample().len(), SamplePayload::MAX_BYTES + 1);
        assert!(m.submit_dry().is_none());
        assert_eq!(m.dry().problem(), Some(PayloadError::TooLong));
        // Editing again clears the problem; nothing typed is a dry run with no message.
        m.edit_sample("");
        assert_eq!(m.dry().problem(), None);
        let request = m.submit_dry().expect("no sample is fine");
        assert!(request.payload.is_none());
    }

    #[test]
    fn a_multibyte_paste_is_cut_on_a_character() {
        let mut m = with_flows(two_flows());
        m.choose(&flow("on"));
        m.open_dry();
        let text = "\u{e9}".repeat(SamplePayload::MAX_BYTES);
        m.edit_sample(&text);
        assert!(m.dry().sample().len() <= SamplePayload::MAX_BYTES + 1);
        assert!(m.dry().sample().chars().all(|c| c == '\u{e9}'));
    }

    #[test]
    fn the_dry_run_is_watched_until_it_ends() {
        let mut m = with_flows(two_flows());
        m.choose(&flow("on"));
        m.open_dry();
        let request = m.submit_dry().unwrap();
        assert_eq!(m.dry().phase(), DryPhase::Starting);
        let g = request.generation;
        m.apply_dry_start(
            g,
            Ok(RunStart {
                run: run_id("dry-1"),
                state: RunState::Queued,
                seq: 1,
            }),
        );
        assert_eq!(m.dry().phase(), DryPhase::Watching);
        assert_eq!(m.dry_watch(), Some((run_id("dry-1"), None)));
        assert_eq!(m.dry().next_watch(), Some(WATCH_DRY));
        m.apply_dry_watch(g, &run_id("dry-1"), Ok(RunWatch::Unchanged));
        assert_eq!(m.dry().phase(), DryPhase::Watching);
        m.apply_dry_watch(
            g,
            &run_id("dry-1"),
            Ok(RunWatch::Changed(detail(RunState::Running, 2))),
        );
        assert_eq!(m.dry_watch(), Some((run_id("dry-1"), None)));
        m.apply_dry_watch(
            g,
            &run_id("dry-1"),
            Ok(RunWatch::Changed(detail(RunState::Succeeded, 3))),
        );
        assert_eq!(m.dry().phase(), DryPhase::Finished);
        assert!(m.dry_watch().is_none() && m.dry().next_watch().is_none());
        assert_eq!(m.dry().detail().unwrap().steps.len(), 1);
        // Closing forgets the result.
        m.close_dry();
        assert_eq!(m.dry().phase(), DryPhase::Closed);
        assert!(m.dry().detail().is_none());
    }

    #[test]
    fn a_dry_run_that_does_not_end_stops_being_asked_for() {
        let mut m = with_flows(two_flows());
        m.choose(&flow("on"));
        m.open_dry();
        let g = m.submit_dry().unwrap().generation;
        m.apply_dry_start(
            g,
            Ok(RunStart {
                run: run_id("d"),
                state: RunState::Running,
                seq: 1,
            }),
        );
        for _ in 0..DRY_MAX_WATCHES {
            assert_eq!(m.dry().phase(), DryPhase::Watching);
            m.apply_dry_watch(g, &run_id("d"), Ok(RunWatch::Unchanged));
        }
        assert_eq!(m.dry().phase(), DryPhase::Stalled);
        assert!(m.dry_watch().is_none());
    }

    #[test]
    fn a_failed_watch_marks_the_dry_result_older() {
        let mut m = with_flows(two_flows());
        m.choose(&flow("on"));
        m.open_dry();
        let g = m.submit_dry().unwrap().generation;
        m.apply_dry_start(
            g,
            Ok(RunStart {
                run: run_id("d"),
                state: RunState::Running,
                seq: 1,
            }),
        );
        m.apply_dry_watch(g, &run_id("d"), Err(ApiError::new(ApiErrorKind::Busy)));
        assert!(m.dry().stale());
        m.apply_dry_watch(g, &run_id("d"), Ok(RunWatch::Unchanged));
        assert!(!m.dry().stale());
    }

    #[test]
    fn a_stale_dry_answer_is_dropped() {
        let mut m = with_flows(two_flows());
        m.choose(&flow("on"));
        m.open_dry();
        let old = m.submit_dry().unwrap().generation;
        // The person closed the panel and opened it again before the start answered.
        m.close_dry();
        m.open_dry();
        m.apply_dry_start(
            old,
            Ok(RunStart {
                run: run_id("d"),
                state: RunState::Queued,
                seq: 1,
            }),
        );
        assert_eq!(m.dry().phase(), DryPhase::Input);
        // Watching for another run, or under an old count, changes nothing.
        let g = m.submit_dry().unwrap().generation;
        m.apply_dry_start(
            g,
            Ok(RunStart {
                run: run_id("d"),
                state: RunState::Running,
                seq: 1,
            }),
        );
        m.apply_dry_watch(
            g,
            &run_id("other"),
            Ok(RunWatch::Changed(detail(RunState::Succeeded, 5))),
        );
        m.apply_dry_watch(
            old,
            &run_id("d"),
            Ok(RunWatch::Changed(detail(RunState::Succeeded, 5))),
        );
        assert_eq!(m.dry().phase(), DryPhase::Watching);
        assert!(m.dry().detail().is_none());
    }

    #[test]
    fn a_service_refusal_for_a_flow_that_went_off_shows_the_reason() {
        let mut m = with_flows(two_flows());
        m.choose(&flow("on"));
        m.open_dry();
        let g = m.submit_dry().unwrap().generation;
        m.apply_dry_start(
            g,
            Err(ApiError::new(ApiErrorKind::Refused).with_code(CODE_FLOW_OFF)),
        );
        assert_eq!(m.dry().phase(), DryPhase::Failed(DryFailure::FlowOff));
        // An unknown outcome says so and does not invite a blind retry.
        m.open_dry();
        let g = m.submit_dry().unwrap().generation;
        m.apply_dry_start(g, Err(ApiError::new(ApiErrorKind::UnknownOutcome)));
        assert_eq!(m.dry().phase(), DryPhase::Failed(DryFailure::Unconfirmed));
        assert!(DryFailure::Unconfirmed.sentence().contains("run list"));
    }

    #[test]
    fn no_action_variant_changes_state_but_the_dry_run() {
        let actions = [
            HistoryAction::Reload,
            HistoryAction::MoreFlows,
            HistoryAction::Choose(flow("a")),
            HistoryAction::MoreRuns,
            HistoryAction::ReloadRuns,
            HistoryAction::OpenRun(run_id("r")),
            HistoryAction::CloseRun,
            HistoryAction::OpenDry,
            HistoryAction::CloseDry,
            HistoryAction::EditSample("x".to_owned()),
            HistoryAction::EditAgain,
            HistoryAction::RunDry,
        ];
        let changing: Vec<&HistoryAction> = actions.iter().filter(|a| a.changes_state()).collect();
        assert_eq!(changing, [&HistoryAction::RunDry]);
    }

    #[test]
    fn an_awaiting_run_shows_its_facts_without_a_way_to_answer() {
        // The detail of a waiting run carries the facts; the model has no action to answer it.
        let waiting = RunDetail::new(
            RunState::AwaitingConfirmation,
            5,
            vec![],
            vec![],
            Some(Awaiting::from_parts("cap", Some("print_a"), Some(240))),
        );
        let mut m = with_runs(vec![row(1, "awaiting_confirmation")]);
        m.open_run(&run_id("run-1"));
        let g = m.open_generation();
        m.apply_detail(&run_id("run-1"), g, Ok(waiting));
        let open = m.open().unwrap();
        assert_eq!(
            open.detail
                .as_ref()
                .unwrap()
                .awaiting
                .as_ref()
                .unwrap()
                .labels,
            Some(240)
        );
        assert_eq!(open.next_watch(), Some(WATCH_WAITING));
    }
}
