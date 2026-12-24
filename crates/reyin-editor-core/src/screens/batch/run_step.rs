//! Step 5 of the batch job: print, watch, pause and recover (mockup P-23).
//!
//! The person presses Print on a checked plan, confirms in a window of the operating system, and
//! watches the run: counts and speed, a paged list of results, pause, continue, stop, retry of the
//! failed rows, the choice after an interrupted run, and a batch that a flow made and that waits
//! for its Start. The same screen opens from the list of recent batches, so it works from a
//! [`BatchRef`] and not from steps 1 to 4.
//!
//! **What the host does, what this module does.** The host keeps the plan, plans it again under the
//! person's origin, starts it and holds the journal; this module is the view-model: the data the
//! host answers with ([`RunStatus`], [`RunRow`], [`StartOutcome`]), the state of the screen
//! ([`RunScreen`], [`RunLoad`]), the number of the mockup state it is in ([`run_state`]) and every
//! sentence. The journal holds no cell value, so a row here is a number, a line, a state and a fixed
//! sentence for its failure code; the code itself is text and appears only in "Details".
//!
//! **Polling, not events.** The service's event receivers can lose events, so the screen asks for the
//! status on a timer. [`next_poll_delay`] is the pure rule (fast while labels are going out, slow
//! while a person has to act, none once the batch is finished); a change of [`RunStatus::seq`]
//! tells the screen to ask for its rows again.
//!
//! **Pages.** Results are listed at most [`RUN_PAGE`] (100, the service's own cap) at a time: the
//! screen has Previous, Next and "Jump to row", and never holds more than one page.
//!
//! **Not built here.** "Add to queue" and the mockup's state 1 ("Added to the print queue") wait for
//! the queue. "Retry from row N" and "print the rest after a stop" have no call in the
//! service (a retry takes failed rows only, and never an interrupted one: that can print a label
//! twice), so they are not offered. A batch is never started again "on purpose" from the failure
//! screen: a start with the same plan returns the batch that already exists.
//!
//! **Mockup states** (numbers of P-23, see [`run_state`]): 2 ready, big batch; 3 printing; 4
//! paused; 5 some rows failed; 6 interrupted by a restart; 7 restarted, secret batch; 8 stopped; 9
//! done with failed rows; 10 printer offline; 11 big batch running; 12 could not start; 13 odd
//! names; and the states the mockup has no number for: ready, done, stopping, awaiting start (a
//! flow's batch with a Start button, RR-14), opening and failed.

use crate::screens::api::{ApiError, PageRequest, SERVICE_ROW_CAP};
use crate::screens::batch::data_step::group_thousands;
use crate::screens::batch::preview_step::{BlockingView, NoticeView, PlanSummary};
use crate::screens::text::{DisplayText, display_text};
use std::time::Duration;

/// More prints than this need the person's explicit "I checked the printers and paper" (UI plan,
/// UI-CONFIRM-LARGE; owned by the UI, not a limit of the core). It counts prints, that is labels
/// with every copy. The label pack flow and the print queue drawer use the same constant.
pub const CONFIRM_LARGE_PRINTS: u64 = 1_000;

/// The most result rows one page holds: the service's own cap.
pub const RUN_PAGE: u32 = SERVICE_ROW_CAP;

/// The most recent batches listed.
pub const MAX_RECENT: usize = 10;

/// The most characters of a title or a name on this screen.
pub const MAX_NAME_CHARS: usize = 80;

/// The longest a poll waits while labels are going out.
pub const POLL_FAST: Duration = Duration::from_secs(2);

/// How long a poll waits while a person has to act, or nothing moves.
pub const POLL_SLOW: Duration = Duration::from_secs(8);

/// Whether `prints` need the "I checked the printers and paper" box.
#[must_use]
pub const fn needs_large_confirmation(prints: u64) -> bool {
    prints > CONFIRM_LARGE_PRINTS
}

/// A batch the host knows, by an opaque number it made. A batch the person started here is
/// `Local`: the editor's own engine holds it. A batch a flow made is `Daemon`: the background
/// service holds it and the editor only looks at it, lets it start or stops it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BatchRef {
    /// A batch of the editor's own engine.
    Local(u64),
    /// A batch of the background service.
    Daemon(u64),
}

impl BatchRef {
    /// Whether the background service holds the batch.
    #[must_use]
    pub const fn is_daemon(self) -> bool {
        matches!(self, Self::Daemon(_))
    }

    /// The number, for the host's own table.
    #[must_use]
    pub const fn number(self) -> u64 {
        match self {
            Self::Local(n) | Self::Daemon(n) => n,
        }
    }
}

/// Where a batch stands, as the journal says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunPhase {
    /// Made, waiting for its Start (a flow's batch).
    Pending,
    /// Labels are going out.
    Running,
    /// Waiting for a person or a printer.
    Paused,
    /// Stop was pressed; the jobs are being cancelled.
    Stopping,
    /// Stopped.
    Stopped,
    /// Every row printed or skipped.
    Done,
    /// Nothing left to send, but some rows failed or are doubtful.
    DoneWithFailures,
    /// The engine failed. Nothing prints.
    Failed,
}

impl RunPhase {
    /// The phase of a journal state name (`completed_with_failures` and `completed-with-failures`
    /// both read). A name this version does not know reads as [`RunPhase::Failed`], the phase that
    /// prints nothing.
    #[must_use]
    pub fn from_name(name: &str) -> Self {
        match name.replace('-', "_").as_str() {
            "pending" => Self::Pending,
            "running" => Self::Running,
            "paused" => Self::Paused,
            "canceling" => Self::Stopping,
            "canceled" => Self::Stopped,
            "completed" => Self::Done,
            "completed_with_failures" => Self::DoneWithFailures,
            _ => Self::Failed,
        }
    }

    /// Whether nothing more will happen without a person pressing something (the poll stops).
    #[must_use]
    pub const fn is_finished(self) -> bool {
        matches!(
            self,
            Self::Stopped | Self::Done | Self::DoneWithFailures | Self::Failed
        )
    }
}

/// Rows by state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RunCounts {
    /// Valid rows not yet in a submitted chunk.
    pub pending: u64,
    /// Rows in a chunk recorded for submission.
    pub queued: u64,
    /// Rows being printed.
    pub printing: u64,
    /// Rows with every copy confirmed.
    pub printed: u64,
    /// Rows that failed.
    pub failed: u64,
    /// Rows never sent.
    pub skipped: u64,
    /// Rows with an unknown outcome.
    pub interrupted: u64,
}

impl RunCounts {
    /// Rows still to go out.
    #[must_use]
    pub const fn waiting(&self) -> u64 {
        self.pending + self.queued + self.printing
    }

    /// Every row.
    #[must_use]
    pub const fn total(&self) -> u64 {
        self.pending
            + self.queued
            + self.printing
            + self.printed
            + self.failed
            + self.skipped
            + self.interrupted
    }
}

/// Why a batch is paused, in a short list the screen can write a sentence for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PauseKind {
    /// The person paused it.
    User,
    /// Too many labels failed in a row.
    Error,
    /// The printer reported a problem (paper, cover, ribbon).
    PrinterProblem,
    /// The printer does not answer.
    PrinterOffline,
    /// Reyin restarted while printing.
    Restart,
    /// Reyin was closed while printing.
    Shutdown,
    /// A label may or may not have printed: a person decides.
    NeedsPerson,
    /// The batch holds a secret value that was not kept, so it cannot carry on.
    SecretsNotKept,
    /// A label waited more than 24 hours: it is not sent again, and the batch cannot go on.
    Expired,
    /// Held by a person.
    Held,
    /// A reason this version has no sentence for; the text is for "Details" only.
    Unknown(DisplayText),
}

impl PauseKind {
    /// Every reason with a sentence of its own, by the slug the host reads it from.
    pub const KNOWN_SLUGS: [&'static str; 10] = [
        "user",
        "error",
        "printer",
        "offline",
        "restart",
        "shutdown",
        "needs-person",
        "secrets-not-kept",
        "expired",
        "held",
    ];

    /// The reason of a slug. Anything else is [`PauseKind::Unknown`], cleaned and bounded.
    #[must_use]
    pub fn from_slug(slug: &str) -> Self {
        match slug {
            "user" => Self::User,
            "error" => Self::Error,
            "printer" => Self::PrinterProblem,
            "offline" => Self::PrinterOffline,
            "restart" => Self::Restart,
            "shutdown" => Self::Shutdown,
            "needs-person" => Self::NeedsPerson,
            "secrets-not-kept" => Self::SecretsNotKept,
            "expired" => Self::Expired,
            "held" => Self::Held,
            other => Self::Unknown(display_text(other, 40)),
        }
    }

    /// The sentence for the headline: plain words, no code.
    #[must_use]
    pub const fn sentence(&self) -> &'static str {
        match self {
            Self::User => "Paused. You paused this batch.",
            Self::Error => "Paused. Several labels in a row were not accepted.",
            Self::PrinterProblem => "Paused. The printer reported a problem.",
            Self::PrinterOffline => "The printer is not responding.",
            Self::Restart => "Reyin restarted while printing.",
            Self::Shutdown => "Paused. Reyin was closed while printing.",
            Self::NeedsPerson => "We do not know if some labels were printed.",
            Self::SecretsNotKept => "Reyin restarted. This batch cannot carry on.",
            Self::Expired => "Paused. A label waited too long.",
            Self::Held => "Paused. The batch is on hold.",
            Self::Unknown(_) => "Paused.",
        }
    }

    /// What to do next, in a sentence.
    #[must_use]
    pub const fn help(&self) -> &'static str {
        match self {
            Self::User | Self::Shutdown | Self::Held | Self::Unknown(_) => {
                "Press Continue when you are ready. Labels already sent are not sent again."
            }
            Self::Error => {
                "Look at the failed rows below, fix the cause, then continue or retry the failed rows."
            }
            Self::PrinterProblem => {
                "Check the paper, the ribbon and the cover, then continue. The next label has not been sent."
            }
            Self::PrinterOffline => {
                "Check the power and the cable, then try again. Nothing printed after the last label sent."
            }
            Self::Restart | Self::NeedsPerson => {
                "Reyin never decides this for you. Choose what to do with the labels that may have printed."
            }
            Self::SecretsNotKept => {
                "The batch has a secret value, so it is not kept after a restart. Run the batch again from the file and choose the rows you still need."
            }
            Self::Expired => {
                "Labels that waited more than 24 hours are not sent again. Check which labels came out, stop the batch, then print the missing ones again."
            }
        }
    }
}

/// A batch's status, as the host reads it from the journal. No cell value is in it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunStatus {
    /// The batch.
    pub batch: BatchRef,
    /// The title: the file name for a batch started here, a fixed name for a flow's batch.
    pub title: DisplayText,
    /// The printer's name, when the host knows it.
    pub printer: Option<DisplayText>,
    /// Where the batch stands.
    pub phase: RunPhase,
    /// Why it is paused, when it is.
    pub pause: Option<PauseKind>,
    /// Rows by state.
    pub counts: RunCounts,
    /// Rows in the batch.
    pub rows: u64,
    /// Labels in the batch (every copy).
    pub labels: u64,
    /// The service's change counter: a new number means the rows may have changed.
    pub seq: u64,
    /// Whether the batch can carry on after a restart.
    pub resumable: bool,
    /// The batch holds a secret value (its values are not stored).
    pub secret_present: bool,
    /// The doubtful labels (first, last) when a person has to decide.
    pub doubtful: Option<(u32, u32)>,
    /// The code the batch failed with, for "Details".
    pub error_code: Option<DisplayText>,
}

impl RunStatus {
    /// A status with the numbers a test or a fake needs and nothing else.
    #[must_use]
    pub fn new(batch: BatchRef, title: &str, phase: RunPhase, counts: RunCounts) -> Self {
        Self {
            batch,
            title: display_text(title, MAX_NAME_CHARS),
            printer: None,
            phase,
            pause: None,
            counts,
            rows: counts.total(),
            labels: counts.total(),
            seq: 1,
            resumable: true,
            secret_present: false,
            doubtful: None,
            error_code: None,
        }
    }
}

/// How one row of the result list stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunRowState {
    /// Not sent yet.
    Waiting,
    /// In a chunk that is on its way.
    Sending,
    /// Sent: every copy confirmed.
    Sent,
    /// The printer did not accept it.
    Failed,
    /// Never sent.
    NotSent,
    /// Unknown: it may or may not have printed.
    Unknown,
}

impl RunRowState {
    /// The state of a journal row state name. A name this version does not know is
    /// [`RunRowState::Unknown`].
    #[must_use]
    pub fn from_name(name: &str) -> Self {
        match name {
            "pending" => Self::Waiting,
            "queued" | "printing" => Self::Sending,
            "printed" => Self::Sent,
            "failed" => Self::Failed,
            "skipped" => Self::NotSent,
            _ => Self::Unknown,
        }
    }

    /// The word on the screen.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Waiting => "Waiting",
            Self::Sending => "Sending",
            Self::Sent => "Sent",
            Self::Failed => "Failed",
            Self::NotSent => "Not sent",
            Self::Unknown => "Unknown",
        }
    }
}

/// The sentence for a failed row, by the journal's error code. A code this version does not know
/// gets the generic sentence; the code itself is text and goes to "Details" only.
#[must_use]
pub fn failure_sentence(code: Option<&str>) -> &'static str {
    match code.unwrap_or("") {
        "E_MEDIA_EMPTY" => "The printer was out of paper.",
        "E_COVER_OPEN" => "The printer cover was open.",
        "E_RIBBON_OUT" => "The printer was out of ribbon.",
        "E_PRINTER_OFFLINE"
        | "E_PRINTER_NOT_FOUND"
        | "E_TRANSPORT_GONE"
        | "E_TRANSPORT_PIPE"
        | "E_TRANSPORT_TIMEOUT"
        | "E_TRANSPORT_BUSY" => "The printer did not respond.",
        "E_QR_DOES_NOT_FIT" | "E_QR_VERIFY_FAILED" => "The QR code did not fit the label.",
        "E_DOCUMENT_TOO_LARGE" => "The label was too large for the printer.",
        "E_INVALID_DOCUMENT" | "E_UNSUPPORTED_FORMAT" => "The printer rejected the label.",
        "E_UNSUPPORTED_OPTION" => "Reyin did not send the label: a setting is not allowed for it.",
        _ => "The printer reported an error.",
    }
}

/// The sentence for a row that was never sent, by the journal's skip reason. Anything unknown is
/// the plain "not sent".
#[must_use]
pub fn skipped_sentence(reason: Option<&str>) -> &'static str {
    match reason.unwrap_or("") {
        "invalid" => "Not sent: the row could not be printed.",
        "range" => "Not sent: the row is outside the chosen range.",
        "cancelled" | "canceled" => "Not sent: the batch was stopped.",
        _ => "Not sent.",
    }
}

/// One row of the result list. A number, a line, a state and a sentence: the journal holds no value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunRow {
    /// The row number: the position among the data rows, from 1.
    pub row_no: u64,
    /// The physical line, for display only.
    pub line: Option<u64>,
    /// How the row stands.
    pub state: RunRowState,
    /// What happened, in a fixed sentence (a failed, not-sent or unknown row).
    pub reason: Option<&'static str>,
    /// The journal's code, for "Details".
    pub code: Option<DisplayText>,
}

impl RunRow {
    /// A row from the journal's own words: its state name, error code and skip reason.
    #[must_use]
    pub fn from_journal(
        row_no: u64,
        line: Option<u64>,
        state: &str,
        error_code: Option<&str>,
        skip_reason: Option<&str>,
    ) -> Self {
        let state = RunRowState::from_name(state);
        let reason = match state {
            RunRowState::Failed => Some(failure_sentence(error_code)),
            RunRowState::NotSent => Some(skipped_sentence(skip_reason)),
            RunRowState::Unknown => Some("It may or may not have printed."),
            _ => None,
        };
        Self {
            row_no,
            line,
            state,
            reason,
            code: error_code
                .filter(|c| !c.is_empty())
                .map(|c| display_text(c, 40)),
        }
    }

    /// "row 7 (line 9)".
    #[must_use]
    pub fn label(&self) -> String {
        match self.line {
            Some(line) => format!(
                "row {} (line {})",
                group_thousands(self.row_no),
                group_thousands(line)
            ),
            None => format!("row {}", group_thousands(self.row_no)),
        }
    }
}

/// Which rows the result list shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum RunFilter {
    /// Every row.
    #[default]
    All,
    /// Rows that failed or whose outcome is unknown.
    Failures,
}

impl RunFilter {
    /// The filters in order.
    pub const ALL: [Self; 2] = [Self::All, Self::Failures];

    /// The chip's label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Failures => "Failures only",
        }
    }
}

/// What the person chose after an interrupted run. Nothing is chosen for them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolveChoice {
    /// Send again from the first label that was never confirmed. A doubtful label may print twice.
    FirstUnconfirmed,
    /// Send again from this label (the label and the ones after it may print twice).
    FromLabel(u32),
    /// Continue after the doubtful labels. Nothing is sent again; they stay unprinted.
    Skip,
}

/// The three choices of an interrupted run, as the screen lists them. None is the default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolveOption {
    /// The choice's button label.
    pub label: &'static str,
    /// What it does, in a sentence.
    pub help: &'static str,
}

/// The choices after an interrupted run, in the order of the mockup.
pub const RESOLVE_OPTIONS: [ResolveOption; 3] = [
    ResolveOption {
        label: "Continue from the first label that is not confirmed",
        help: "A label that was already printed may print twice.",
    },
    ResolveOption {
        label: "Continue from label number",
        help: "Pick this if you saw the earlier labels come out of the printer.",
    },
    ResolveOption {
        label: "Skip the doubtful labels and continue",
        help: "They stay unprinted. You can print them again later.",
    },
];

/// Which of the three the person picked on screen. `None` until they pick one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ResolvePick {
    /// Nothing picked yet: the Continue button stays off.
    #[default]
    Nothing,
    /// The first unconfirmed label.
    First,
    /// A label number typed by the person.
    FromLabel,
    /// Skip the doubtful labels.
    Skip,
}

/// The call the person's pick and typed number make, or the sentence that says what is wrong.
///
/// # Errors
/// A sentence when nothing was picked, or the label number is not a whole number inside the
/// doubtful range.
pub fn resolve_choice(
    pick: ResolvePick,
    typed: &str,
    doubtful: Option<(u32, u32)>,
) -> Result<ResolveChoice, &'static str> {
    match pick {
        ResolvePick::Nothing => Err("Choose what to do first."),
        ResolvePick::First => Ok(ResolveChoice::FirstUnconfirmed),
        ResolvePick::Skip => Ok(ResolveChoice::Skip),
        ResolvePick::FromLabel => {
            let n: u32 = typed
                .trim()
                .parse()
                .map_err(|_| "The label number must be a whole number from 1.")?;
            if n == 0 {
                return Err("The label number must be a whole number from 1.");
            }
            if let Some((from, to)) = doubtful
                && !(from..=to.saturating_add(1)).contains(&n)
            {
                return Err("Choose a label number inside the doubtful labels.");
            }
            Ok(ResolveChoice::FromLabel(n))
        }
    }
}

/// What saving the failed rows did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailedRowsOutcome {
    /// The file was written with this many rows.
    Saved(u64),
    /// The file was written with this many rows, and there were more: it holds the first ones.
    SavedCut(u64),
    /// The person closed the save window: nothing was written.
    Cancelled,
    /// There was no failed row to save.
    NothingToSave,
}

/// What a start answers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StartOutcome {
    /// The person did not confirm in the operating system's window: nothing was started.
    Declined,
    /// The batch started, or the same plan had already started one (`created` false: nothing was
    /// created and nothing prints twice).
    Started {
        /// The batch.
        batch: BatchRef,
        /// False when the batch already existed.
        created: bool,
    },
    /// The file or the settings are not what the preview checked: check again.
    Changed,
    /// The printer has not passed the hostile-value test set, so this was the first time the rows
    /// were checked against it. Show the result and confirm again.
    Checked(Box<CheckedView>),
}

/// What the first real check of a batch for a printer without the hostile-value gate found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckedView {
    /// Rows in the batch.
    pub selected: u64,
    /// Rows that print.
    pub ready: u64,
    /// Rows that print with a warning.
    pub attention: u64,
    /// Rows that cannot print.
    pub invalid: u64,
    /// Labels that will print (every copy).
    pub labels: u64,
    /// What stops the batch, if anything.
    pub blocking: Vec<BlockingView>,
    /// What does not (for example that only escape codes are sent).
    pub notices: Vec<NoticeView>,
}

impl CheckedView {
    /// Whether the person may go on: nothing blocks and something prints.
    #[must_use]
    pub fn can_go_on(&self) -> bool {
        self.blocking.is_empty() && self.labels > 0
    }

    /// The counts in words.
    #[must_use]
    pub fn line(&self) -> String {
        format!(
            "{} ready, {} need a look, {} cannot print, {} labels to print",
            group_thousands(self.ready),
            group_thousands(self.attention),
            group_thousands(self.invalid),
            group_thousands(self.labels)
        )
    }
}

/// The sentence for a start that failed, by the error's code. Plain words; the code is for "Details".
#[must_use]
pub fn start_failure_sentence(error: &ApiError) -> &'static str {
    match error.code {
        Some("batch_busy") => {
            "Reyin is already printing as many batches as it can at once. Wait for one to finish."
        }
        Some("plan_refused" | "plan_failed") => {
            "Reyin could not plan this batch again. Check the batch and try again."
        }
        Some("blocked") => "Reyin cannot start this batch as it is.",
        Some("data_dir_locked") => {
            "The background service holds Reyin's data folder. Stop it or wait, then check again."
        }
        Some("not_started") => "Nothing was started.",
        Some("printer_not_ready") => {
            "Batch printing is not available for this printer yet. Single labels still print from the Print tab."
        }
        Some("already_started") => {
            "This batch was already started. A batch with the same file and settings is running or finished. Starting it again would print every label twice."
        }
        Some("starting") => "A start is already running. Wait for it to finish.",
        // A window the gate would not open: the person did nothing wrong, and nothing was sent.
        Some("dialog_busy") => ApiError::DIALOG_BUSY_SENTENCE,
        _ => "Reyin could not start printing. Nothing was printed.",
    }
}

/// The sentence for an action (pause, continue, stop, retry, save, the choice) that did not work.
#[must_use]
pub fn action_failure_sentence(error: &ApiError) -> &'static str {
    match error.code {
        Some("retry_refused") => {
            "Retrying runs without you present, and this printer has not passed the checks that needs. Run the batch again from the file."
        }
        Some("batch_state") => "The batch is not in a state where that is possible any more.",
        Some("daemon_batch") => "A batch a flow made can only be started or stopped from here.",
        Some("data_dir_locked") => {
            "The background service holds Reyin's data folder. Stop it or wait, then check again."
        }
        Some("not_saved") => "The file could not be saved. Nothing was changed.",
        Some("dialog_busy") => ApiError::DIALOG_BUSY_SENTENCE,
        Some("changed") => {
            "The batch changed while you were deciding, so nothing was sent. Look at it again."
        }
        _ => match error.kind {
            crate::screens::ApiErrorKind::UnknownOutcome => {
                "Reyin could not confirm that this worked. Look at the counts, then press it again if it did not."
            }
            _ => "That did not work. Nothing was changed.",
        },
    }
}

/// What the screen is doing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunLoad {
    /// Ready to print: the plan of step 4, with the Print button.
    Ready(Box<PlanSummary>),
    /// The native window, the second check and the start are running.
    Starting,
    /// The first real check of the rows found this: confirm again.
    Checked(Box<CheckedView>),
    /// The file or the settings are not what the preview checked.
    Changed,
    /// The batch could not be started.
    CouldNotStart(ApiError),
    /// The same plan had already started this batch.
    AlreadyStarted(BatchRef),
    /// The background service holds the data folder (D2): "Check again".
    Locked,
    /// A batch is being opened (from the recent list).
    Opening,
    /// A status could not be read.
    Failed(ApiError),
    /// A batch and its status.
    Status(Box<RunStatus>),
}

/// The state of the screen. The rows are one page; the host holds the rest.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunScreen {
    /// What is on screen.
    pub load: RunLoad,
    /// The "I checked the printers and paper" box.
    pub large_ack: bool,
    /// Which rows the list shows.
    pub filter: RunFilter,
    /// The page of rows on screen (never more than [`RUN_PAGE`]).
    pub rows: Vec<RunRow>,
    /// The first row number of each page shown so far; the last is the page on screen.
    pub page_starts: Vec<u64>,
    /// Whether a next page exists.
    pub more: bool,
    /// The row number the next page starts at, when there is one.
    pub next_from: Option<u64>,
    /// How many rows the filter matches, when the host says.
    pub total: Option<u64>,
    /// A page of rows is being asked for.
    pub loading_rows: bool,
    /// An action (pause, stop, retry, ...) is running: a second press is ignored.
    pub busy: bool,
    /// A sentence about the last thing that did not work.
    pub notice: Option<&'static str>,
    /// The choice after an interrupted run.
    pub pick: ResolvePick,
    /// The label number typed for "continue from label number".
    pub from_label: String,
    /// The row number typed in "Jump to row".
    pub jump: String,
    /// The speed so far.
    pub rate: Rate,
    /// The status `seq` the rows on screen were read at.
    pub rows_seq: Option<u64>,
}

impl RunScreen {
    /// A screen ready to print the plan of step 4.
    #[must_use]
    pub fn ready(summary: PlanSummary) -> Self {
        Self::with_load(RunLoad::Ready(Box::new(summary)))
    }

    /// A screen opening a batch.
    #[must_use]
    pub fn opening() -> Self {
        Self::with_load(RunLoad::Opening)
    }

    /// A screen with nothing chosen and nothing loaded.
    #[must_use]
    pub fn with_load(load: RunLoad) -> Self {
        Self {
            load,
            large_ack: false,
            filter: RunFilter::All,
            rows: Vec::new(),
            page_starts: vec![0],
            more: false,
            next_from: None,
            total: None,
            loading_rows: false,
            busy: false,
            notice: None,
            pick: ResolvePick::Nothing,
            from_label: String::new(),
            jump: String::new(),
            rate: Rate::default(),
            rows_seq: None,
        }
    }

    /// Forget the rows on screen (a new filter, another batch).
    pub fn clear_rows(&mut self) {
        self.rows.clear();
        self.page_starts = vec![0];
        self.more = false;
        self.next_from = None;
        self.total = None;
        self.rows_seq = None;
    }

    /// The status on screen, if a batch is.
    #[must_use]
    pub fn status(&self) -> Option<&RunStatus> {
        match &self.load {
            RunLoad::Status(status) => Some(status),
            _ => None,
        }
    }

    /// The prints this screen is about to start, when the plan says: the labels of the checked
    /// plan, or of the first real check.
    #[must_use]
    pub fn prints(&self) -> Option<u64> {
        match &self.load {
            RunLoad::Ready(summary) => summary.labels,
            RunLoad::Checked(checked) => Some(checked.labels),
            _ => None,
        }
    }

    /// Whether Print may be pressed: a big batch needs the box.
    #[must_use]
    pub fn can_print(&self) -> bool {
        match &self.load {
            RunLoad::Ready(summary) => {
                summary.ready > 0
                    && !matches!(
                        crate::screens::batch::preview_step::Gate::of(summary),
                        crate::screens::batch::preview_step::Gate::RawElement
                            | crate::screens::batch::preview_step::Gate::Other(_)
                            | crate::screens::batch::preview_step::Gate::PrinterNotReady(_)
                    )
                    && (!self.prints().is_some_and(needs_large_confirmation) || self.large_ack)
                    && !self.busy
            }
            RunLoad::Checked(checked) => {
                checked.can_go_on()
                    && (!needs_large_confirmation(checked.labels) || self.large_ack)
                    && !self.busy
            }
            _ => false,
        }
    }

    /// The request for the page of rows that starts at `from_row` (a row number).
    #[must_use]
    pub const fn page() -> PageRequest {
        PageRequest::new(RUN_PAGE, RUN_PAGE)
    }
}

/// The number of the mockup state a screen is in, and the states the mockup has no number for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunState {
    /// Nothing loaded yet, or opening a batch.
    Loading,
    /// Ready to print (no number in the mockup: the build has no queue, so Print is primary).
    Ready,
    /// 2: ready, a big batch (asks first).
    ReadyBig,
    /// The first real check of the rows for a printer without the gate: confirm again.
    Checked,
    /// The file or the settings changed since the preview.
    Changed,
    /// 3: printing.
    Printing,
    /// 4: paused.
    Paused,
    /// 5: some rows failed.
    SomeFailed,
    /// 6: Reyin restarted while printing.
    Interrupted,
    /// 7: restarted, secret batch.
    SecretRestart,
    /// 8: stopped by you.
    Stopped,
    /// Stop was pressed and the jobs are being cancelled.
    Stopping,
    /// Done, nothing failed (no number in the mockup).
    Done,
    /// 9: done, with failed rows.
    DoneWithFailed,
    /// 10: the printer is offline.
    PrinterOffline,
    /// 11: a big batch is running.
    BigRunning,
    /// 12: could not start (also "this batch was already started").
    CouldNotStart,
    /// 13: odd names (shown as text).
    OddNames,
    /// A flow's batch waits for its Start (RR-14).
    AwaitingStart,
    /// The engine failed; nothing prints.
    Failed,
    /// The background service holds the data folder.
    Locked,
}

impl RunState {
    /// The number of the mockup state, or 0 for a state the mockup has no number for.
    #[must_use]
    pub const fn number(self) -> u8 {
        match self {
            Self::ReadyBig => 2,
            Self::Printing => 3,
            Self::Paused => 4,
            Self::SomeFailed => 5,
            Self::Interrupted => 6,
            Self::SecretRestart => 7,
            Self::Stopped => 8,
            Self::DoneWithFailed => 9,
            Self::PrinterOffline => 10,
            Self::BigRunning => 11,
            Self::CouldNotStart => 12,
            Self::OddNames => 13,
            _ => 0,
        }
    }

    /// A short name, for a golden file and a test message.
    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Loading => "loading",
            Self::Ready => "ready",
            Self::ReadyBig => "ready-big",
            Self::Checked => "checked",
            Self::Changed => "changed",
            Self::Printing => "printing",
            Self::Paused => "paused",
            Self::SomeFailed => "some-failed",
            Self::Interrupted => "interrupted",
            Self::SecretRestart => "secret-restart",
            Self::Stopped => "stopped",
            Self::Stopping => "stopping",
            Self::Done => "done",
            Self::DoneWithFailed => "done-with-failed",
            Self::PrinterOffline => "printer-offline",
            Self::BigRunning => "big-running",
            Self::CouldNotStart => "could-not-start",
            Self::OddNames => "odd-names",
            Self::AwaitingStart => "awaiting-start",
            Self::Failed => "failed",
            Self::Locked => "locked",
        }
    }
}

/// Whether a text on screen was cleaned or looks like markup: the odd-names state.
fn odd(text: &str) -> bool {
    text.contains(['<', '>', '&', '"', '\u{2026}'])
}

/// The state a screen is in. Priority: what stops the run comes first, then what needs a person,
/// then how big the run is; odd names only decide a state that would be plain printing or done.
#[must_use]
pub fn run_state(screen: &RunScreen) -> RunState {
    match &screen.load {
        RunLoad::Opening => RunState::Loading,
        RunLoad::Starting => RunState::Loading,
        RunLoad::Locked => RunState::Locked,
        RunLoad::Changed => RunState::Changed,
        RunLoad::CouldNotStart(_) | RunLoad::AlreadyStarted(_) | RunLoad::Failed(_) => {
            RunState::CouldNotStart
        }
        RunLoad::Checked(_) => RunState::Checked,
        RunLoad::Ready(summary) => {
            if summary.labels.is_some_and(needs_large_confirmation) {
                RunState::ReadyBig
            } else {
                RunState::Ready
            }
        }
        RunLoad::Status(status) => status_state(status, screen),
    }
}

fn status_state(status: &RunStatus, screen: &RunScreen) -> RunState {
    let counts = &status.counts;
    let base = match status.phase {
        RunPhase::Pending => return RunState::AwaitingStart,
        RunPhase::Failed => return RunState::Failed,
        RunPhase::Stopping => return RunState::Stopping,
        RunPhase::Stopped => RunState::Stopped,
        RunPhase::DoneWithFailures => RunState::DoneWithFailed,
        RunPhase::Done => RunState::Done,
        RunPhase::Paused => match &status.pause {
            Some(PauseKind::SecretsNotKept) => return RunState::SecretRestart,
            Some(PauseKind::Restart | PauseKind::Shutdown) if status.secret_present => {
                return RunState::SecretRestart;
            }
            Some(PauseKind::NeedsPerson) => return RunState::Interrupted,
            Some(PauseKind::Restart | PauseKind::Shutdown) if counts.interrupted > 0 => {
                return RunState::Interrupted;
            }
            _ if status.doubtful.is_some() => return RunState::Interrupted,
            Some(PauseKind::PrinterOffline) => return RunState::PrinterOffline,
            Some(PauseKind::Error) => return RunState::SomeFailed,
            _ if counts.failed > 0 => return RunState::SomeFailed,
            _ => RunState::Paused,
        },
        RunPhase::Running => {
            if needs_large_confirmation(status.labels) {
                RunState::BigRunning
            } else {
                RunState::Printing
            }
        }
    };
    let plain = matches!(
        base,
        RunState::Printing | RunState::BigRunning | RunState::Done
    );
    let odd_text = odd(status.title.as_str())
        || status.printer.as_ref().is_some_and(|p| odd(p.as_str()))
        || screen
            .rows
            .iter()
            .any(|r| r.code.as_ref().is_some_and(|c| odd(c.as_str())));
    if plain && odd_text {
        RunState::OddNames
    } else {
        base
    }
}

/// How long the screen waits before it reads the status again, or `None` when nothing will change
/// without a person pressing something (the poll stops).
#[must_use]
pub fn next_poll_delay(state: RunState) -> Option<Duration> {
    match state {
        RunState::Printing | RunState::BigRunning | RunState::Stopping | RunState::OddNames => {
            Some(POLL_FAST)
        }
        RunState::Paused
        | RunState::SomeFailed
        | RunState::Interrupted
        | RunState::PrinterOffline
        | RunState::AwaitingStart => Some(POLL_SLOW),
        RunState::Loading
        | RunState::Ready
        | RunState::ReadyBig
        | RunState::Checked
        | RunState::Changed
        | RunState::SecretRestart
        | RunState::Stopped
        | RunState::Done
        | RunState::DoneWithFailed
        | RunState::CouldNotStart
        | RunState::Failed
        | RunState::Locked => None,
    }
}

/// The speed of a run, from the status read on each poll. Pure: the screen gives it the time.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rate {
    samples: Vec<(u64, u64)>,
}

impl Rate {
    const KEEP: usize = 12;

    /// Note that `printed` rows were sent at `millis` (any steady clock).
    pub fn record(&mut self, millis: u64, printed: u64) {
        if self
            .samples
            .last()
            .is_some_and(|(at, count)| millis <= *at || printed < *count)
        {
            // A clock that went back, or a count that did: start again.
            self.samples.clear();
        }
        self.samples.push((millis, printed));
        if self.samples.len() > Self::KEEP {
            self.samples.remove(0);
        }
    }

    /// Rows sent a second over the samples kept, when there are enough of them.
    #[must_use]
    pub fn per_second(&self) -> Option<f64> {
        let (first, last) = (self.samples.first()?, self.samples.last()?);
        let seconds = last.0.checked_sub(first.0)? as f64 / 1000.0;
        if seconds < 1.0 || last.1 <= first.1 {
            return None;
        }
        Some((last.1 - first.1) as f64 / seconds)
    }

    /// "About 3 minutes left", or `None` when there is no speed yet.
    #[must_use]
    pub fn time_left(&self, waiting: u64) -> Option<String> {
        let speed = self.per_second()?;
        let seconds = (waiting as f64 / speed).ceil() as u64;
        Some(match seconds {
            0..=59 => "Less than a minute left".to_owned(),
            60..=89 => "About 1 minute left".to_owned(),
            s if s < 3600 => format!("About {} minutes left", (s + 30) / 60),
            s => format!(
                "About {} hours {} minutes left",
                s / 3600,
                (s % 3600 + 30) / 60
            ),
        })
    }
}

/// The counts of a status in words: "83 sent · 59 waiting · 0 failed".
#[must_use]
pub fn counts_line(status: &RunStatus) -> String {
    let c = &status.counts;
    let mut line = format!(
        "{} sent \u{b7} {} waiting \u{b7} {} failed",
        group_thousands(c.printed),
        group_thousands(c.waiting()),
        group_thousands(c.failed)
    );
    if c.interrupted > 0 {
        line.push_str(&format!(
            " \u{b7} {} unknown",
            group_thousands(c.interrupted)
        ));
    }
    if c.skipped > 0 {
        line.push_str(&format!(" \u{b7} {} not sent", group_thousands(c.skipped)));
    }
    line
}

/// The big headline of a status, by state.
#[must_use]
pub fn headline(status: &RunStatus, state: RunState) -> DisplayText {
    let labels = group_thousands(status.labels);
    let sentence = match state {
        RunState::Printing | RunState::BigRunning | RunState::OddNames => {
            format!("Printing {labels} labels")
        }
        RunState::Paused
        | RunState::SomeFailed
        | RunState::Interrupted
        | RunState::PrinterOffline => match &status.pause {
            Some(kind) if state == RunState::SomeFailed => {
                format!("Stopped. {}", kind.sentence())
            }
            Some(kind) => kind.sentence().to_owned(),
            None => "Paused.".to_owned(),
        },
        RunState::SecretRestart => PauseKind::SecretsNotKept.sentence().to_owned(),
        RunState::Stopped => "Stopped".to_owned(),
        RunState::Stopping => "Stopping\u{2026}".to_owned(),
        RunState::Done => format!("Done: {labels} labels sent"),
        RunState::DoneWithFailed => format!(
            "Done: {} of {} rows sent",
            group_thousands(status.counts.printed),
            group_thousands(status.rows)
        ),
        RunState::AwaitingStart => "Waiting for you to start this batch".to_owned(),
        RunState::Failed => "Reyin could not carry on with this batch".to_owned(),
        _ => "Batch".to_owned(),
    };
    display_text(&sentence, 160)
}

/// What a sentence under the headline says for a state: what happened and what to do.
#[must_use]
pub fn explanation(status: &RunStatus, state: RunState) -> Option<String> {
    let c = &status.counts;
    Some(match state {
        RunState::Paused | RunState::PrinterOffline => status.pause.as_ref()?.help().to_owned(),
        RunState::SomeFailed => format!(
            "{} {} not accepted. Rows already sent are not printed again. {}",
            group_thousands(c.failed),
            if c.failed == 1 { "row was" } else { "rows were" },
            status.pause.as_ref().map_or("", PauseKind::help)
        ),
        RunState::Interrupted => format!(
            "We do not know if {} {} printed. {} labels are confirmed and {} are waiting. We never choose for you.",
            group_thousands(c.interrupted),
            if c.interrupted == 1 { "label" } else { "labels" },
            group_thousands(c.printed),
            group_thousands(c.waiting()),
        ),
        RunState::SecretRestart => format!(
            "{} rows were sent, {} never started and {} are unknown. {}",
            group_thousands(c.printed),
            group_thousands(c.waiting() + c.skipped),
            group_thousands(c.interrupted),
            PauseKind::SecretsNotKept.help()
        ),
        RunState::Stopped => format!(
            "You stopped this batch. The {} labels already sent are not taken back. The other {} rows were not sent.",
            group_thousands(c.printed),
            group_thousands(c.waiting() + c.skipped)
        ),
        RunState::DoneWithFailed => format!(
            "{} {} not print. You can print them again now or save them as a file.",
            group_thousands(c.failed + c.interrupted),
            if c.failed + c.interrupted == 1 { "row did" } else { "rows did" }
        ),
        RunState::AwaitingStart => {
            "A flow made this batch and it waits for you. Nothing has been printed. Press Start to print it."
                .to_owned()
        }
        RunState::Failed => {
            "Nothing prints. Look at the results below, then run the batch again from the file."
                .to_owned()
        }
        _ => return None,
    })
}

/// The text of a file of failed rows: row number, line and the fixed sentence of the reason, one
/// row per line. It holds no value of the data (the journal has none). Every text field is quoted
/// and a text that starts with a character a spreadsheet runs as a formula is prefixed with an
/// apostrophe, so opening the file in a spreadsheet cannot run anything.
#[must_use]
pub fn failed_rows_file(rows: &[RunRow]) -> String {
    let mut out = String::from("\"row\",\"line\",\"result\",\"reason\",\"code\"\r\n");
    for row in rows {
        let line = row.line.map_or_else(String::new, |l| l.to_string());
        let code = row.code.as_ref().map_or("", DisplayText::as_str);
        out.push_str(&format!(
            "{},{},{},{},{}\r\n",
            csv_field(&row.row_no.to_string()),
            csv_field(&line),
            csv_field(row.state.label()),
            csv_field(row.reason.unwrap_or("")),
            csv_field(code),
        ));
    }
    out
}

/// One quoted field, safe to open in a spreadsheet.
#[must_use]
pub fn csv_field(text: &str) -> String {
    let mut safe = String::new();
    if text.starts_with(['=', '+', '-', '@', '\t', '\r', '\n']) {
        safe.push('\'');
    }
    safe.push_str(text);
    format!("\"{}\"", safe.replace('"', "\"\""))
}

/// How many rows the person is shown in the headline of the failed-rows list: "3 failed rows".
#[must_use]
pub fn failures_chip(status: &RunStatus) -> String {
    let n = status.counts.failed + status.counts.interrupted;
    format!("Failures only ({})", group_thousands(n))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screens::api::PlanHandle;
    use crate::screens::batch::preview_step::CopiesSource;

    fn summary(labels: u64) -> PlanSummary {
        PlanSummary {
            handle: PlanHandle::issue(1),
            rows_in_file: labels,
            selected: labels,
            ready: labels,
            attention: 0,
            invalid: 0,
            skipped: 0,
            labels: Some(labels),
            printer: display_text("Warehouse printer", 80),
            media: Some(display_text("100 x 60 mm", 40)),
            range: (1, labels),
            range_chosen: false,
            copies: CopiesSource::Each(1),
            checked: true,
            blocking: Vec::new(),
            notices: Vec::new(),
            counters: Vec::new(),
            secret_present: false,
            masked_names: Vec::new(),
            same_problem: None,
        }
    }

    fn counts(printed: u64, waiting: u64, failed: u64) -> RunCounts {
        RunCounts {
            printed,
            pending: waiting,
            failed,
            ..RunCounts::default()
        }
    }

    fn status(phase: RunPhase, c: RunCounts) -> RunStatus {
        RunStatus::new(BatchRef::Local(1), "orders-week-46.csv", phase, c)
    }

    fn screen_of(status: RunStatus) -> RunScreen {
        RunScreen::with_load(RunLoad::Status(Box::new(status)))
    }

    #[test]
    fn run_state_for_each_p23_state() {
        // 2: ready, big batch.
        let big = RunScreen::ready(summary(12_416));
        assert_eq!(run_state(&big), RunState::ReadyBig);
        assert_eq!(run_state(&big).number(), 2);
        // The plain ready screen has no number.
        assert_eq!(run_state(&RunScreen::ready(summary(142))), RunState::Ready);
        // 3: printing, 4: paused, 5: some failed.
        let printing = screen_of(status(RunPhase::Running, counts(83, 59, 0)));
        assert_eq!(run_state(&printing).number(), 3);
        let mut paused = status(RunPhase::Paused, counts(83, 59, 0));
        paused.pause = Some(PauseKind::PrinterProblem);
        assert_eq!(run_state(&screen_of(paused)).number(), 4);
        let mut failed = status(RunPhase::Paused, counts(82, 59, 1));
        failed.pause = Some(PauseKind::Error);
        assert_eq!(run_state(&screen_of(failed)).number(), 5);
        // 6: interrupted (a restart with unknown rows), never automatic.
        let mut unsure = status(RunPhase::Paused, counts(83, 56, 0));
        unsure.counts.interrupted = 3;
        unsure.pause = Some(PauseKind::NeedsPerson);
        unsure.doubtful = Some((84, 86));
        assert_eq!(run_state(&screen_of(unsure)).number(), 6);
        // 7: a restarted secret batch.
        let mut secret = status(RunPhase::Paused, counts(83, 56, 0));
        secret.pause = Some(PauseKind::SecretsNotKept);
        secret.secret_present = true;
        secret.resumable = false;
        assert_eq!(run_state(&screen_of(secret)).number(), 7);
        // 8: stopped. 9: done with failed rows.
        assert_eq!(
            run_state(&screen_of(status(RunPhase::Stopped, counts(83, 59, 0)))).number(),
            8
        );
        assert_eq!(
            run_state(&screen_of(status(
                RunPhase::DoneWithFailures,
                counts(140, 0, 2)
            )))
            .number(),
            9
        );
        // 10: printer offline.
        let mut offline = status(RunPhase::Paused, counts(44, 98, 0));
        offline.pause = Some(PauseKind::PrinterOffline);
        assert_eq!(run_state(&screen_of(offline)).number(), 10);
        // 11: a big batch running.
        let big_run = status(RunPhase::Running, counts(8_210, 4_203, 3));
        assert_eq!(run_state(&screen_of(big_run)).number(), 11);
        // 12: could not start, also "already started".
        let could_not = RunScreen::with_load(RunLoad::CouldNotStart(ApiError::new(
            crate::screens::ApiErrorKind::Refused,
        )));
        assert_eq!(run_state(&could_not).number(), 12);
        assert_eq!(
            run_state(&RunScreen::with_load(RunLoad::AlreadyStarted(
                BatchRef::Local(1)
            )))
            .number(),
            12
        );
        // 13: odd names.
        let mut odd_names = status(RunPhase::Running, counts(1, 140, 0));
        odd_names.title = display_text("<img src=x onerror=alert(1)> Robin \"Drop\" & Co", 80);
        assert_eq!(run_state(&screen_of(odd_names)).number(), 13);
        // States the mockup has no number for.
        assert_eq!(
            run_state(&screen_of(status(RunPhase::Pending, counts(0, 5, 0)))),
            RunState::AwaitingStart
        );
        assert_eq!(
            run_state(&screen_of(status(RunPhase::Done, counts(142, 0, 0)))),
            RunState::Done
        );
        assert_eq!(
            run_state(&screen_of(status(RunPhase::Failed, counts(1, 0, 0)))),
            RunState::Failed
        );
        assert_eq!(run_state(&RunScreen::opening()), RunState::Loading);
        assert_eq!(
            run_state(&RunScreen::with_load(RunLoad::Locked)),
            RunState::Locked
        );
    }

    #[test]
    fn every_state_has_a_unique_slug() {
        let all = [
            RunState::Loading,
            RunState::Ready,
            RunState::ReadyBig,
            RunState::Checked,
            RunState::Changed,
            RunState::Printing,
            RunState::Paused,
            RunState::SomeFailed,
            RunState::Interrupted,
            RunState::SecretRestart,
            RunState::Stopped,
            RunState::Stopping,
            RunState::Done,
            RunState::DoneWithFailed,
            RunState::PrinterOffline,
            RunState::BigRunning,
            RunState::CouldNotStart,
            RunState::OddNames,
            RunState::AwaitingStart,
            RunState::Failed,
            RunState::Locked,
        ];
        let mut slugs: Vec<&str> = all.iter().map(|s| s.slug()).collect();
        slugs.sort_unstable();
        slugs.dedup();
        assert_eq!(slugs.len(), all.len());
        // The mockup numbers 2 to 13 are each held by exactly one state.
        for n in 2..=13u8 {
            assert_eq!(
                all.iter().filter(|s| s.number() == n).count(),
                1,
                "mockup state {n}"
            );
        }
    }

    #[test]
    fn large_batch_needs_the_checkbox_over_1000_prints() {
        assert_eq!(CONFIRM_LARGE_PRINTS, 1_000);
        assert!(!needs_large_confirmation(1_000));
        assert!(needs_large_confirmation(1_001));
        // At 1,000 prints Print works at once; at 1,001 it needs the box.
        assert!(RunScreen::ready(summary(1_000)).can_print());
        let mut big = RunScreen::ready(summary(1_001));
        assert!(!big.can_print(), "the box is not ticked");
        big.large_ack = true;
        assert!(big.can_print());
        // The first real check of a printer without the gate asks for the box when it counts more.
        let checked = CheckedView {
            selected: 600,
            ready: 600,
            attention: 0,
            invalid: 0,
            labels: 1_800,
            blocking: Vec::new(),
            notices: Vec::new(),
        };
        let mut screen = RunScreen::with_load(RunLoad::Checked(Box::new(checked)));
        assert!(!screen.can_print());
        screen.large_ack = true;
        assert!(screen.can_print());
        // A blocked check cannot be confirmed, ticked or not.
        let blocked = CheckedView {
            selected: 1,
            ready: 0,
            attention: 0,
            invalid: 1,
            labels: 0,
            blocking: vec![BlockingView::RawElement],
            notices: Vec::new(),
        };
        let mut blocked = RunScreen::with_load(RunLoad::Checked(Box::new(blocked)));
        blocked.large_ack = true;
        assert!(!blocked.can_print());
        // Nothing to print: Print is off.
        assert!(!RunScreen::ready(summary(0)).can_print());
    }

    #[test]
    fn a_printer_that_cannot_print_batches_has_print_off_with_one_honest_sentence() {
        let mut plan = summary(142);
        plan.checked = false;
        plan.labels = None;
        plan.blocking = vec![BlockingView::from_slug(
            "driver_not_automation_safe",
            Some("Label printer"),
        )];
        let mut screen = RunScreen::ready(plan);
        screen.large_ack = true;
        assert!(!screen.can_print(), "no box and no press turns Print on");
        let gate = crate::screens::batch::preview_step::Gate::of(match &screen.load {
            RunLoad::Ready(s) => s,
            _ => panic!("ready"),
        });
        let sentence = gate.sentence().expect("a sentence");
        assert!(
            sentence
                .as_str()
                .contains("Batch printing is not available for this printer yet")
        );
        assert!(sentence.as_str().contains("Single labels still print"));
        let mut error = ApiError::new(crate::screens::ApiErrorKind::Refused);
        error.code = Some("printer_not_ready");
        assert!(start_failure_sentence(&error).contains("Single labels still print"));
    }

    #[test]
    fn poll_delay_by_state() {
        assert_eq!(next_poll_delay(RunState::Printing), Some(POLL_FAST));
        assert_eq!(next_poll_delay(RunState::BigRunning), Some(POLL_FAST));
        assert_eq!(next_poll_delay(RunState::Stopping), Some(POLL_FAST));
        for slow in [
            RunState::Paused,
            RunState::SomeFailed,
            RunState::Interrupted,
            RunState::PrinterOffline,
            RunState::AwaitingStart,
        ] {
            assert_eq!(next_poll_delay(slow), Some(POLL_SLOW), "{slow:?}");
        }
        for none in [
            RunState::Done,
            RunState::DoneWithFailed,
            RunState::Stopped,
            RunState::Failed,
            RunState::SecretRestart,
            RunState::CouldNotStart,
            RunState::Ready,
        ] {
            assert_eq!(next_poll_delay(none), None, "{none:?}");
        }
        assert!(POLL_FAST < POLL_SLOW);
        // Every finished phase stops the poll.
        for phase in [
            RunPhase::Stopped,
            RunPhase::Done,
            RunPhase::DoneWithFailures,
            RunPhase::Failed,
        ] {
            let s = screen_of(status(phase, counts(1, 0, 0)));
            assert_eq!(next_poll_delay(run_state(&s)), None, "{phase:?}");
            assert!(phase.is_finished());
        }
    }

    /// Core no longer resumes a job that waited more than 24 hours, so the words never ask the
    /// person to continue it.
    #[test]
    fn an_expired_pause_does_not_ask_to_continue() {
        let help = PauseKind::Expired.help();
        assert!(help.contains("24 hours"), "{help}");
        assert!(!help.to_lowercase().contains("continue"), "{help}");
    }

    #[test]
    fn known_pause_slugs_have_sentences_unknown_is_generic() {
        for slug in PauseKind::KNOWN_SLUGS {
            let kind = PauseKind::from_slug(slug);
            assert!(!matches!(kind, PauseKind::Unknown(_)), "{slug}");
            assert!(!kind.sentence().is_empty() && !kind.help().is_empty());
            // Plain words: no code and no markup in a sentence.
            for text in [kind.sentence(), kind.help()] {
                assert!(!text.contains(['<', '>', '{', '&', '_']), "{text}");
            }
        }
        // Anything else is the generic sentence; the text is kept for "Details" only, cleaned.
        let unknown = PauseKind::from_slug("<img src=x onerror=alert(1)>\u{202E}");
        assert_eq!(unknown.sentence(), "Paused.");
        let PauseKind::Unknown(text) = &unknown else {
            panic!("unknown");
        };
        assert!(!text.as_str().contains('\u{202E}'));
        assert!(!unknown.sentence().contains("img"));
        // A very long unknown slug is cut.
        let long = "x".repeat(500);
        let PauseKind::Unknown(text) = PauseKind::from_slug(&long) else {
            panic!("unknown");
        };
        assert!(text.chars() <= 40);
    }

    #[test]
    fn interrupted_offers_three_choices_and_none_is_default() {
        assert_eq!(RESOLVE_OPTIONS.len(), 3);
        assert_eq!(ResolvePick::default(), ResolvePick::Nothing);
        // Nothing is chosen for the person: with no pick, no call can be made.
        assert!(resolve_choice(ResolvePick::Nothing, "", Some((84, 86))).is_err());
        assert_eq!(
            resolve_choice(ResolvePick::First, "", None),
            Ok(ResolveChoice::FirstUnconfirmed)
        );
        assert_eq!(
            resolve_choice(ResolvePick::Skip, "", None),
            Ok(ResolveChoice::Skip)
        );
        assert_eq!(
            resolve_choice(ResolvePick::FromLabel, " 85 ", Some((84, 86))),
            Ok(ResolveChoice::FromLabel(85))
        );
        // A label number must be a whole number inside the doubtful range (or just after it).
        for bad in ["", "0", "-1", "abc", "1.5", "99", "83"] {
            assert!(
                resolve_choice(ResolvePick::FromLabel, bad, Some((84, 86))).is_err(),
                "{bad:?}"
            );
        }
        assert_eq!(
            resolve_choice(ResolvePick::FromLabel, "87", Some((84, 86))),
            Ok(ResolveChoice::FromLabel(87))
        );
        // The warning that a label may print twice is in the words of the first two choices.
        assert!(RESOLVE_OPTIONS[0].help.contains("twice"));
    }

    #[test]
    fn rows_page_never_exceeds_100() {
        assert_eq!(RUN_PAGE, 100);
        assert_eq!(RUN_PAGE, SERVICE_ROW_CAP);
        assert_eq!(RunScreen::page().limit(), 100);
        assert_eq!(PageRequest::new(1_000, RUN_PAGE).limit(), 100);
        // A screen starts with one page start and no rows.
        let screen = RunScreen::opening();
        assert_eq!(screen.page_starts, vec![0]);
        assert!(screen.rows.is_empty());
    }

    #[test]
    fn row_sentences_are_fixed_and_codes_stay_in_details() {
        let row = RunRow::from_journal(83, Some(85), "failed", Some("E_MEDIA_EMPTY"), None);
        assert_eq!(row.reason, Some("The printer was out of paper."));
        assert_eq!(row.label(), "row 83 (line 85)");
        assert_eq!(
            row.code.as_ref().map(DisplayText::as_str),
            Some("E_MEDIA_EMPTY")
        );
        // An unknown code is the generic sentence, never the code text.
        let odd = RunRow::from_journal(
            1,
            None,
            "failed",
            Some("<script>alert(1)</script>\u{202E}"),
            None,
        );
        assert_eq!(odd.reason, Some("The printer reported an error."));
        assert!(
            !odd.code
                .as_ref()
                .expect("a code")
                .as_str()
                .contains('\u{202E}')
        );
        assert_eq!(odd.label(), "row 1");
        // Not sent, unknown, sent, waiting.
        assert_eq!(
            RunRow::from_journal(2, None, "skipped", None, Some("<b>x</b>")).reason,
            Some("Not sent.")
        );
        assert_eq!(
            RunRow::from_journal(3, None, "interrupted", None, None).state,
            RunRowState::Unknown
        );
        assert_eq!(
            RunRow::from_journal(4, None, "printed", None, None).reason,
            None
        );
        assert_eq!(
            RunRow::from_journal(5, None, "pending", None, None)
                .state
                .label(),
            "Waiting"
        );
        // A state this version does not know is unknown, not sent.
        assert_eq!(RunRowState::from_name("zzz"), RunRowState::Unknown);
    }

    #[test]
    fn unknown_phase_reads_as_failed() {
        assert_eq!(
            RunPhase::from_name("completed_with_failures"),
            RunPhase::DoneWithFailures
        );
        assert_eq!(
            RunPhase::from_name("completed-with-failures"),
            RunPhase::DoneWithFailures
        );
        assert_eq!(RunPhase::from_name("canceling"), RunPhase::Stopping);
        assert_eq!(RunPhase::from_name("from the future"), RunPhase::Failed);
    }

    #[test]
    fn failed_rows_file_is_injection_safe() {
        let hostile = RunRow {
            row_no: 3,
            line: Some(5),
            state: RunRowState::Failed,
            reason: Some("The printer reported an error."),
            code: Some(display_text("=HYPERLINK(\"http://x\",\"y\")", 40)),
        };
        let file = failed_rows_file(&[
            hostile,
            RunRow::from_journal(9, None, "failed", Some("E_COVER_OPEN"), None),
        ]);
        // Every field is quoted and the formula is defanged.
        assert!(file.contains("\"'=HYPERLINK(\"\"http://x\"\",\"\"y\"\")\""));
        for line in file.lines().skip(1) {
            assert!(line.starts_with('"'), "{line}");
            assert!(!line.contains(",=") && !line.contains(",+") && !line.contains(",@"));
        }
        assert!(file.starts_with("\"row\",\"line\",\"result\",\"reason\",\"code\""));
        // Each of the dangerous first characters is prefixed.
        for first in ["=", "+", "-", "@", "\t"] {
            let field = csv_field(&format!("{first}1+1"));
            assert!(field.starts_with("\"'"), "{first:?}: {field}");
        }
        // The file holds the fixed sentence, never a value of the data.
        assert!(file.contains("The printer cover was open."));
        assert!(!file.contains("value"));
    }

    #[test]
    fn rate_needs_samples_and_resets_when_the_count_goes_back() {
        let mut rate = Rate::default();
        assert_eq!(rate.per_second(), None);
        rate.record(0, 0);
        assert_eq!(rate.per_second(), None);
        rate.record(2_000, 8);
        assert_eq!(rate.per_second(), Some(4.0));
        assert_eq!(rate.time_left(240).as_deref(), Some("About 1 minute left"));
        assert_eq!(
            rate.time_left(8).as_deref(),
            Some("Less than a minute left")
        );
        // A count that went back (another batch) starts again.
        rate.record(3_000, 1);
        assert_eq!(rate.per_second(), None);
        // No progress: no speed and no promise.
        let mut stuck = Rate::default();
        stuck.record(0, 5);
        stuck.record(10_000, 5);
        assert_eq!(stuck.per_second(), None);
        assert_eq!(stuck.time_left(10), None);
    }

    #[test]
    fn action_failures_have_plain_sentences_and_retry_refusal_is_explained() {
        let mut error = ApiError::new(crate::screens::ApiErrorKind::Refused);
        error.code = Some("retry_refused");
        let sentence = action_failure_sentence(&error);
        assert!(sentence.contains("has not passed the checks"));
        for code in [
            Some("batch_state"),
            Some("daemon_batch"),
            Some("data_dir_locked"),
            Some("not_saved"),
            Some("<script>"),
            None,
        ] {
            error.code = code;
            let text = action_failure_sentence(&error);
            assert!(!text.contains(['<', '_', '{']), "{text}");
        }
        let unknown = ApiError::new(crate::screens::ApiErrorKind::UnknownOutcome);
        assert!(action_failure_sentence(&unknown).contains("could not confirm"));
    }

    #[test]
    fn a_refused_window_has_one_sentence_in_both_places() {
        let error = ApiError::dialog_busy();
        assert_eq!(
            start_failure_sentence(&error),
            ApiError::DIALOG_BUSY_SENTENCE
        );
        assert_eq!(
            action_failure_sentence(&error),
            ApiError::DIALOG_BUSY_SENTENCE
        );
        let changed = ApiError::new(crate::screens::ApiErrorKind::Refused).with_code("changed");
        assert!(action_failure_sentence(&changed).contains("Look at it again"));
    }

    #[test]
    fn start_failure_sentences_are_plain() {
        for code in [
            Some("batch_busy"),
            Some("plan_refused"),
            Some("blocked"),
            Some("data_dir_locked"),
            Some("not_started"),
            Some("something else"),
            None,
        ] {
            let mut error = ApiError::new(crate::screens::ApiErrorKind::Refused);
            error.code = code;
            let sentence = start_failure_sentence(&error);
            assert!(!sentence.contains(['<', '_', '{']), "{sentence}");
        }
    }

    #[test]
    fn counts_and_headlines_say_it_in_words() {
        let mut s = status(RunPhase::Running, counts(83, 59, 0));
        s.labels = 142;
        assert_eq!(counts_line(&s), "83 sent \u{b7} 59 waiting \u{b7} 0 failed");
        assert_eq!(
            headline(&s, RunState::Printing).as_str(),
            "Printing 142 labels"
        );
        let mut done = status(RunPhase::DoneWithFailures, counts(140, 0, 2));
        done.rows = 142;
        assert_eq!(
            headline(&done, RunState::DoneWithFailed).as_str(),
            "Done: 140 of 142 rows sent"
        );
        assert_eq!(failures_chip(&done), "Failures only (2)");
        assert!(
            explanation(&done, RunState::DoneWithFailed)
                .expect("a point in the file")
                .contains("2 rows did not print")
        );
        // Nothing is said with a code or markup.
        for text in [
            explanation(&done, RunState::DoneWithFailed).expect("a sentence"),
            headline(&done, RunState::DoneWithFailed)
                .as_str()
                .to_owned(),
        ] {
            assert!(!text.contains(['<', '{']));
        }
    }

    #[test]
    fn batch_run_has_no_queue_ending_until_core_queues_batches() {
        // The engine's queue takes a pack plan, not a plain batch (its module says so), so a batch
        // cannot wait in the queue yet: "Add to queue" and the mockup's state 1 stay off, and the
        // drawer's empty state does not promise it. A package that lets the queue take a batch
        // removes this test with the change.
        let source = include_str!("run_step.rs");
        let code: String = source
            .split("#[cfg(test)]")
            .next()
            .unwrap_or("")
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!code.contains("Add to queue"));
        assert!(!code.contains("Added to the print queue"));
        assert!(
            ![RunState::Ready, RunState::ReadyBig]
                .iter()
                .any(|s| s.slug().contains("queue"))
        );
    }

    #[test]
    fn a_batch_ref_names_who_holds_it() {
        assert!(BatchRef::Daemon(2).is_daemon());
        assert!(!BatchRef::Local(2).is_daemon());
        assert_eq!(BatchRef::Daemon(7).number(), 7);
        assert_ne!(BatchRef::Local(1), BatchRef::Daemon(1));
    }
}
