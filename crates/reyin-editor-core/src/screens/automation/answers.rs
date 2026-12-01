//! The answers a person gives to runs that wait for them: [`AnswerApi`], what crosses
//! it, the pure rules for which answers a waiting run offers, and the in-memory implementation for
//! [`crate::screens::fakes::FakeAutomationApi`]. The real adapter is in the desktop host
//! (`reyin-editor-ui`, `host/control/answers.rs`).
//!
//! * [`AnswerApi::awaiting_runs`] is the **inbox**: the runs of the enabled flows that wait over a
//!   print limit or for a decision, composed on the host from `flow.list`, `flow.history` and
//!   `flow.run_status`. It is bounded ([`INBOX_FLOW_CAP`] flows, [`INBOX_ROW_CAP`] rows) and says so
//!   when it cuts.
//! * [`AnswerApi::confirm_run`] (`flow.confirm_run`), [`AnswerApi::retry_run`] and
//!   [`AnswerApi::skip_run`] (`flow.resolve_run`, action `retry` or `skip`) are **confirmed**: the host reads the run again, builds
//!   the dialog from what it read (the run's change counter, the held step and the step's label
//!   count) and sends the call only after the person pressed Confirm in a native dialog bound to
//!   exactly that operation (the action is part of it, so a Skip answer cannot be spent on a
//!   retry). The page passes only the run's id: it cannot set a count, a step or a hash.
//! * [`AnswerApi::stop_run`] (`flow.cancel_run`) is **not confirmed** and is listed in
//!   `UNCONFIRMED_MUTATIONS` (BA-23): the screen sends it only for a run that waits or was
//!   interrupted, and it prints nothing; a script can fire it but cannot make anything print.
//! * After the dialog and before the answer is spent the host reads the run once more: if it
//!   changed, nothing is sent ([`NotNow::Changed`]). After an answer it reads the run again
//!   ([`AnswerDone`]): a run that parked again at a later step asks again, and the screen says so.
//!   The daemon takes no expected change counter, so a second client is not guarded (BA-25, a
//!   candidate for the cloud version).
//!
//! Text from the service ([`WaitingRun::flow`], a held step) is a [`DisplayText`]; every other line
//! is a fixed sentence.

use super::history::{Awaiting, Hold, RunId};
use super::hub::RunState;
use crate::screens::api::{ApiError, ApiErrorKind};
use crate::screens::text::{DisplayText, display_text};
use async_trait::async_trait;
use std::sync::Mutex;

/// The most enabled flows the inbox looks at (one history read each, one after the other).
pub const INBOX_FLOW_CAP: usize = 50;
/// The most waiting runs the inbox lists. Answer these and read again for more.
pub const INBOX_ROW_CAP: usize = 16;
/// How many runs of one flow the inbox reads (newest first).
pub const INBOX_RUNS_PER_FLOW: u32 = 5;
/// The longest flow name kept.
pub const FLOW_NAME_CHARS: usize = 80;

/// One run that waits for a person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WaitingRun {
    /// The run's id, for the next call.
    pub run: RunId,
    /// The flow it belongs to (its name).
    pub flow: DisplayText,
    /// `AwaitingConfirmation` or `Interrupted`.
    pub state: RunState,
    /// Unix seconds the run started, when the service says.
    pub started_at: Option<u64>,
    /// What the run waits for, when the service holds it and says.
    pub awaiting: Option<Awaiting>,
}

impl WaitingRun {
    /// A waiting run with the flow's name cleaned.
    #[must_use]
    pub fn new(
        run: RunId,
        flow: &str,
        state: RunState,
        started_at: Option<u64>,
        awaiting: Option<Awaiting>,
    ) -> Self {
        Self {
            run,
            flow: display_text(flow, FLOW_NAME_CHARS),
            state,
            started_at,
            awaiting,
        }
    }
}

/// The runs that wait for a person.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Inbox {
    /// The waiting runs, at most [`INBOX_ROW_CAP`].
    pub rows: Vec<WaitingRun>,
    /// More flows exist than the inbox looked at ([`INBOX_FLOW_CAP`]).
    pub more_flows: bool,
    /// More waiting runs exist than are listed ([`INBOX_ROW_CAP`], or five runs of a flow).
    pub more_runs: bool,
}

impl Inbox {
    /// The line that says the list is cut, if it is.
    #[must_use]
    pub const fn cut_line(&self) -> Option<&'static str> {
        match (self.more_flows, self.more_runs) {
            (true, true) => Some(
                "Showing the first 50 flows and the first 16 waiting runs. Answer these and read again for more.",
            ),
            (true, false) => Some("Showing the first 50 flows."),
            (false, true) => {
                Some("Showing the first 16 waiting runs. Answer these and read again for more.")
            }
            (false, false) => None,
        }
    }
}

/// Why an answer was not asked for (nothing was shown to the person and nothing was sent).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotNow {
    /// The run is not waiting any more (another client or the service answered it).
    NotWaiting(RunState),
    /// All automation is paused: the service refuses an answer first.
    Paused,
    /// The connection that started the run is quarantined.
    Quarantined,
    /// The service no longer holds the run, or says why it waits in words this version does not know.
    HoldUnknown,
    /// The run changed while the dialog was open (its change counter or what it waits for), so the
    /// answer was not spent.
    Changed,
}

impl NotNow {
    /// The sentence shown.
    #[must_use]
    pub const fn sentence(self) -> &'static str {
        match self {
            Self::NotWaiting(_) => "This run is not waiting any more. Read the list again.",
            Self::Paused => {
                "Automation is paused, so this run cannot be answered. Resume automation first (Flows tab)."
            }
            Self::Quarantined => {
                "The connection that started this run is quarantined. Release the connection first (Flows tab)."
            }
            Self::HoldUnknown => {
                "The service no longer holds this run, or waits for something this version does not know. Read the list again."
            }
            Self::Changed => {
                "This run changed while you were deciding, so nothing was sent. Look at it again."
            }
        }
    }
}

/// What an answer did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnswerKind {
    /// Print a run that is over a limit.
    Confirm,
    /// Try the step of an interrupted run again.
    Retry,
    /// Go past the step of an interrupted run without doing it again.
    Skip,
    /// End the run.
    Stop,
}

/// The run after an answer, read again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnswerDone {
    /// The run's state now, when it could be read (otherwise the state the answer reported).
    pub state: RunState,
    /// Set when the run waits again (it went on and parked at a later step).
    pub awaiting: Option<Awaiting>,
    /// The service said `batches_untouched`: a batch the skipped step made is left going.
    pub batches_untouched: bool,
}

/// How an answer ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AnswerOutcome {
    /// The service took the answer.
    Done(AnswerDone),
    /// The person said no (or the dialog did not open: one at a time, and a short wait after each).
    Declined,
    /// Not asked: the run is in a state that cannot take this answer now.
    NotNow(NotNow),
}

/// What the answers a run in `state` offers, and the one fixed line that says why.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AnswerChoices {
    /// Print the run (over a limit, and nothing else holds it).
    pub confirm: bool,
    /// Try the interrupted step again.
    pub retry: bool,
    /// Go past the interrupted step without doing it again.
    pub skip: bool,
    /// End the run.
    pub stop: bool,
    /// What the run waits for, in words.
    pub note: &'static str,
}

/// The answers offered for a run: chosen by **why a waiting run waits** (`awaiting`, from the
/// service), so no button is shown that the service would refuse. `None` for a run that needs no
/// answer.
#[must_use]
pub const fn answer_choices(state: RunState, awaiting: Option<&Awaiting>) -> Option<AnswerChoices> {
    match state {
        RunState::AwaitingConfirmation => Some(match awaiting {
            Some(a) => match a.hold {
                Hold::Cap => AnswerChoices {
                    confirm: true,
                    retry: false,
                    skip: false,
                    stop: true,
                    note: Hold::Cap.sentence(),
                },
                Hold::Paused => AnswerChoices {
                    confirm: false,
                    retry: false,
                    skip: false,
                    stop: true,
                    note: Hold::Paused.sentence(),
                },
                Hold::Quarantined => AnswerChoices {
                    confirm: false,
                    retry: false,
                    skip: false,
                    stop: true,
                    note: Hold::Quarantined.sentence(),
                },
                Hold::Other => AnswerChoices {
                    confirm: false,
                    retry: false,
                    skip: false,
                    stop: false,
                    note: Hold::Other.sentence(),
                },
            },
            None => AnswerChoices {
                confirm: false,
                retry: false,
                skip: false,
                stop: false,
                note: NotNow::HoldUnknown.sentence(),
            },
        }),
        RunState::Interrupted => Some(AnswerChoices {
            confirm: false,
            retry: true,
            skip: true,
            stop: true,
            note: "The service stopped while this run was working. Try the step again, skip it, or stop the run. A step tried again may be done twice if nobody knows whether it finished; a skipped step is not done again.",
        }),
        _ => None,
    }
}

/// The line under a finished answer: what happened, in fixed words.
#[must_use]
pub fn done_line(kind: AnswerKind, done: &AnswerDone) -> String {
    if let Some(again) = &done.awaiting {
        return match (again.step.as_ref(), again.labels) {
            (Some(step), Some(labels)) => format!(
                "Confirmed. The run went on and now waits again at step {step}: up to {labels} labels. Answer it again to go on."
            ),
            (Some(step), None) => format!(
                "Confirmed. The run went on and now waits again at step {step}. Answer it again to go on."
            ),
            _ => "The run waits again. Read it again to see why.".to_owned(),
        };
    }
    match kind {
        AnswerKind::Confirm => format!(
            "Confirmed. The run is now {}.",
            done.state.label().to_lowercase()
        ),
        AnswerKind::Retry => format!(
            "The step is being tried again. The run is now {}.",
            done.state.label().to_lowercase()
        ),
        AnswerKind::Skip if done.batches_untouched => format!(
            "The step was skipped. The run is now {}. If this run started a batch, it is still going; see Batches.",
            done.state.label().to_lowercase()
        ),
        AnswerKind::Skip => format!(
            "The step was skipped. The run is now {}.",
            done.state.label().to_lowercase()
        ),
        AnswerKind::Stop => format!(
            "The run was stopped. It is now {}.",
            done.state.label().to_lowercase()
        ),
    }
}

/// The line that says a dialog was not confirmed. The person may have pressed Cancel, or the dialog
/// did not open at all because another had just closed.
pub const DECLINED_LINE: &str = "Not confirmed, so nothing was changed. If you did not press Cancel, wait a few seconds and try again.";

/// The calls that answer a waiting run.
#[async_trait(?Send)]
pub trait AnswerApi {
    /// The runs of the enabled flows that wait for a person. A read.
    async fn awaiting_runs(&self) -> Result<Inbox, ApiError>;

    /// `flow.confirm_run`: print a run that is over a limit. The host reads the run, shows a native
    /// dialog built from what it read and sends the call only after the person confirmed it. A
    /// run the service does not know is [`ApiErrorKind::NotFound`] and no dialog opens.
    async fn confirm_run(&self, run: &RunId) -> Result<AnswerOutcome, ApiError>;

    /// `flow.resolve_run` with `action: retry`: try the step of an interrupted run again. Confirmed
    /// the same way.
    async fn retry_run(&self, run: &RunId) -> Result<AnswerOutcome, ApiError>;

    /// `flow.resolve_run` with `action: skip`: go past the step of an interrupted run without doing
    /// it again (labels it already printed stay printed). Confirmed the same way, with a dialog of
    /// its own: an answer for a retry cannot be spent on a skip.
    async fn skip_run(&self, run: &RunId) -> Result<AnswerOutcome, ApiError>;

    /// `flow.cancel_run`: end a waiting or interrupted run. Not confirmed (listed in
    /// `UNCONFIRMED_MUTATIONS`).
    async fn stop_run(&self, run: &RunId) -> Result<AnswerOutcome, ApiError>;
}

// ---- what the screens show ------------------------------------------------------------------------

/// What one answer panel shows (the answer buttons of one waiting run).
#[derive(Clone, Debug, PartialEq)]
pub enum AnswerPhase {
    /// Nothing asked yet.
    Ready,
    /// A call is running (the dialog may be open).
    Working,
    /// The service took the answer.
    Finished(AnswerKind, AnswerDone),
    /// The person said no, or no dialog opened.
    Declined,
    /// Not asked: the run cannot take this answer now.
    NotNow(NotNow),
    /// The call failed.
    Failed(ApiError),
}

impl AnswerPhase {
    /// The phase an outcome leads to.
    #[must_use]
    pub fn from_result(kind: AnswerKind, result: Result<AnswerOutcome, ApiError>) -> Self {
        match result {
            Ok(AnswerOutcome::Done(done)) => Self::Finished(kind, done),
            Ok(AnswerOutcome::Declined) => Self::Declined,
            Ok(AnswerOutcome::NotNow(why)) => Self::NotNow(why),
            Err(error) => Self::Failed(error),
        }
    }

    /// Whether a call is running (the buttons wait).
    #[must_use]
    pub const fn busy(&self) -> bool {
        matches!(self, Self::Working)
    }

    /// Whether the service took the answer.
    #[must_use]
    pub const fn finished(&self) -> bool {
        matches!(self, Self::Finished(..))
    }

    /// The line under the buttons.
    #[must_use]
    pub fn line(&self) -> Option<DisplayText> {
        match self {
            Self::Ready => None,
            Self::Working => Some(DisplayText::fixed_sentence("Working\u{2026}")),
            Self::Finished(kind, done) => Some(display_text(&done_line(*kind, done), 400)),
            Self::Declined => Some(DisplayText::fixed_sentence(DECLINED_LINE)),
            Self::NotNow(why) => Some(DisplayText::fixed_sentence(why.sentence())),
            Self::Failed(error) => Some(error.message.clone()),
        }
    }
}

/// What the inbox shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InboxState {
    /// Reading.
    Loading,
    /// Nothing waits.
    Empty,
    /// Runs wait.
    List,
    /// The read failed.
    Error(ApiErrorKind),
}

impl InboxState {
    /// The state of a read.
    #[must_use]
    pub fn of(result: &Result<Inbox, ApiError>) -> Self {
        match result {
            Ok(inbox) if inbox.rows.is_empty() => Self::Empty,
            Ok(_) => Self::List,
            Err(error) => Self::Error(error.kind),
        }
    }

    /// The sentence of the state, when it has one.
    #[must_use]
    pub const fn reason(self) -> Option<&'static str> {
        match self {
            Self::Loading => Some("Looking for runs that wait for you\u{2026}"),
            Self::Empty => Some(
                "Nothing waits for you. A run lands here when it goes over a print limit, or when the service stopped while it was working.",
            ),
            Self::List => None,
            Self::Error(kind) => Some(kind.sentence()),
        }
    }
}

// ---- the in-memory implementation ---------------------------------------------------------------

/// One call the fake was asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AnswerCall {
    /// `awaiting_runs`.
    Inbox,
    /// `confirm_run`.
    Confirm(RunId),
    /// `retry_run`.
    Retry(RunId),
    /// `skip_run`.
    Skip(RunId),
    /// `stop_run`.
    Stop(RunId),
}

/// What the fake answers.
#[derive(Clone, Debug)]
pub struct AnswerScript {
    /// The inbox.
    pub inbox: Inbox,
    /// What a confirm, a retry or a skip answers.
    pub outcome: AnswerOutcome,
    /// What a stop answers.
    pub stop: AnswerOutcome,
    /// When set, every call fails with this error.
    pub failing: Option<ApiError>,
}

impl Default for AnswerScript {
    fn default() -> Self {
        let done = AnswerOutcome::Done(AnswerDone {
            state: RunState::Running,
            awaiting: None,
            batches_untouched: false,
        });
        Self {
            inbox: Inbox::default(),
            outcome: done.clone(),
            stop: AnswerOutcome::Done(AnswerDone {
                state: RunState::Cancelled,
                awaiting: None,
                batches_untouched: false,
            }),
            failing: None,
        }
    }
}

/// The answers area of [`crate::screens::fakes::FakeAutomationApi`].
#[derive(Default)]
pub struct AnswersFake {
    script: Mutex<AnswerScript>,
    calls: Mutex<Vec<AnswerCall>>,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl AnswersFake {
    /// Change the script.
    pub fn script(&self, change: impl FnOnce(&mut AnswerScript)) {
        change(&mut lock(&self.script));
    }

    /// The calls so far, oldest first.
    #[must_use]
    pub fn calls(&self) -> Vec<AnswerCall> {
        lock(&self.calls).clone()
    }

    /// Seed every text field with the corpus string `text`.
    pub fn seed_hostile(&self, text: &str) {
        self.script(|s| {
            s.inbox = Inbox {
                rows: vec![
                    WaitingRun::new(
                        RunId::new(format!("run-2-{text}")),
                        text,
                        RunState::AwaitingConfirmation,
                        Some(1_700_000_000),
                        Some(Awaiting::from_parts("cap", Some(text), Some(240))),
                    ),
                    WaitingRun::new(
                        RunId::new(format!("run-9-{text}")),
                        text,
                        RunState::Interrupted,
                        Some(1_700_000_100),
                        None,
                    ),
                ],
                more_flows: false,
                more_runs: false,
            };
        });
    }

    fn answer(
        &self,
        call: AnswerCall,
        pick: impl FnOnce(&AnswerScript) -> AnswerOutcome,
    ) -> Result<AnswerOutcome, ApiError> {
        lock(&self.calls).push(call);
        let script = lock(&self.script);
        match &script.failing {
            Some(error) => Err(error.clone()),
            None => Ok(pick(&script)),
        }
    }
}

#[async_trait(?Send)]
impl AnswerApi for super::super::fakes::FakeAutomationApi {
    async fn awaiting_runs(&self) -> Result<Inbox, ApiError> {
        lock(&self.answers.calls).push(AnswerCall::Inbox);
        let script = lock(&self.answers.script);
        match &script.failing {
            Some(error) => Err(error.clone()),
            None => Ok(script.inbox.clone()),
        }
    }

    async fn confirm_run(&self, run: &RunId) -> Result<AnswerOutcome, ApiError> {
        self.answers
            .answer(AnswerCall::Confirm(run.clone()), |s| s.outcome.clone())
    }

    async fn retry_run(&self, run: &RunId) -> Result<AnswerOutcome, ApiError> {
        self.answers
            .answer(AnswerCall::Retry(run.clone()), |s| s.outcome.clone())
    }

    async fn skip_run(&self, run: &RunId) -> Result<AnswerOutcome, ApiError> {
        self.answers
            .answer(AnswerCall::Skip(run.clone()), |s| s.outcome.clone())
    }

    async fn stop_run(&self, run: &RunId) -> Result<AnswerOutcome, ApiError> {
        self.answers
            .answer(AnswerCall::Stop(run.clone()), |s| s.stop.clone())
    }
}

/// An error for a run that is not known (fixed sentence, no daemon text).
#[must_use]
pub fn unknown_run() -> ApiError {
    ApiError::new(ApiErrorKind::NotFound)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::screens::fakes::FakeAutomationApi;

    fn hold(word: &str) -> Awaiting {
        Awaiting::from_parts(word, Some("print"), Some(12))
    }

    fn ready<F: std::future::Future>(f: F) -> F::Output {
        let mut f = std::pin::pin!(f);
        let waker = std::task::Waker::noop();
        let mut cx = std::task::Context::from_waker(waker);
        loop {
            if let std::task::Poll::Ready(v) = f.as_mut().poll(&mut cx) {
                return v;
            }
        }
    }

    #[test]
    fn only_a_cap_hold_offers_the_print_button() {
        let cap = answer_choices(RunState::AwaitingConfirmation, Some(&hold("cap"))).unwrap();
        assert!(cap.confirm && cap.stop && !cap.retry);
        for word in ["paused", "quarantined"] {
            let held = answer_choices(RunState::AwaitingConfirmation, Some(&hold(word))).unwrap();
            assert!(!held.confirm && held.stop && !held.retry, "{word}");
        }
        let other = answer_choices(RunState::AwaitingConfirmation, Some(&hold("other"))).unwrap();
        assert!(!other.confirm && !other.stop);
        let unheld = answer_choices(RunState::AwaitingConfirmation, None).unwrap();
        assert!(!unheld.confirm && !unheld.stop && !unheld.retry);
    }

    #[test]
    fn interrupted_offers_retry_skip_and_stop_only() {
        let c = answer_choices(RunState::Interrupted, None).unwrap();
        assert!(c.retry && c.skip && c.stop && !c.confirm);
        // The note says what each choice does to the interrupted step.
        assert!(c.note.contains("skip it") && c.note.contains("not done again"));
        // A run waiting for confirmation is never offered a skip.
        for hold_word in ["cap", "paused", "quarantined", "other"] {
            let held =
                answer_choices(RunState::AwaitingConfirmation, Some(&hold(hold_word))).unwrap();
            assert!(!held.skip, "{hold_word}");
        }
    }

    #[test]
    fn a_skipped_step_says_so() {
        let done = AnswerDone {
            state: RunState::Running,
            awaiting: None,
            batches_untouched: false,
        };
        let line = done_line(AnswerKind::Skip, &done);
        assert!(
            line.starts_with("The step was skipped.") && !line.contains("Batches"),
            "{line}"
        );
        let kept = AnswerDone {
            batches_untouched: true,
            ..done
        };
        let line = done_line(AnswerKind::Skip, &kept);
        assert!(
            line.contains("If this run started a batch, it is still going; see Batches."),
            "{line}"
        );
    }

    #[test]
    fn no_other_state_offers_an_answer_and_no_live_run_or_run_again_is_offered() {
        for state in [
            RunState::Queued,
            RunState::Running,
            RunState::Succeeded,
            RunState::Failed,
            RunState::Cancelled,
            RunState::TimedOut,
            RunState::Unknown,
        ] {
            assert!(answer_choices(state, None).is_none(), "{state:?}");
        }
    }

    #[test]
    fn a_run_that_waits_again_says_so() {
        let done = AnswerDone {
            state: RunState::AwaitingConfirmation,
            awaiting: Some(Awaiting::from_parts("cap", Some("second"), Some(30))),
            batches_untouched: false,
        };
        let line = done_line(AnswerKind::Confirm, &done);
        assert!(
            line.contains("waits again") && line.contains("30 labels"),
            "{line}"
        );
        let plain = AnswerDone {
            state: RunState::Running,
            awaiting: None,
            batches_untouched: false,
        };
        assert!(done_line(AnswerKind::Confirm, &plain).starts_with("Confirmed."));
    }

    #[test]
    fn the_fake_logs_calls_and_keeps_the_scripted_inbox() {
        let api = FakeAutomationApi::new();
        api.answers.seed_hostile("<b>x</b>");
        let inbox = ready(api.awaiting_runs()).unwrap();
        assert_eq!(inbox.rows.len(), 2);
        let run = inbox.rows[0].run.clone();
        assert!(matches!(
            ready(api.confirm_run(&run)).unwrap(),
            AnswerOutcome::Done(_)
        ));
        assert!(matches!(
            ready(api.stop_run(&run)).unwrap(),
            AnswerOutcome::Done(AnswerDone {
                state: RunState::Cancelled,
                ..
            })
        ));
        assert_eq!(
            api.answers.calls(),
            [
                AnswerCall::Inbox,
                AnswerCall::Confirm(run.clone()),
                AnswerCall::Stop(run)
            ]
        );
    }

    #[test]
    fn a_phase_follows_the_outcome_and_says_what_happened() {
        let done = AnswerDone {
            state: RunState::Running,
            awaiting: None,
            batches_untouched: false,
        };
        let finished = AnswerPhase::from_result(AnswerKind::Confirm, Ok(AnswerOutcome::Done(done)));
        assert!(finished.finished() && !finished.busy());
        assert!(finished.line().unwrap().as_str().starts_with("Confirmed."));
        let declined = AnswerPhase::from_result(AnswerKind::Confirm, Ok(AnswerOutcome::Declined));
        assert!(
            declined
                .line()
                .unwrap()
                .as_str()
                .contains("nothing was changed")
        );
        let not_now =
            AnswerPhase::from_result(AnswerKind::Stop, Ok(AnswerOutcome::NotNow(NotNow::Paused)));
        assert!(not_now.line().unwrap().as_str().contains("paused"));
        let failed = AnswerPhase::from_result(
            AnswerKind::Retry,
            Err(ApiError::new(ApiErrorKind::UnknownOutcome)),
        );
        assert_eq!(
            failed.line().unwrap().as_str(),
            ApiErrorKind::UnknownOutcome.sentence()
        );
        assert!(AnswerPhase::Working.busy());
        assert_eq!(AnswerPhase::Ready.line(), None);
    }

    #[test]
    fn the_inbox_state_follows_the_read() {
        assert_eq!(InboxState::of(&Ok(Inbox::default())), InboxState::Empty);
        let mut full = Inbox::default();
        full.rows.push(WaitingRun::new(
            RunId::new("r".into()),
            "f",
            RunState::Interrupted,
            None,
            None,
        ));
        assert_eq!(InboxState::of(&Ok(full)), InboxState::List);
        let error = InboxState::of(&Err(ApiError::new(ApiErrorKind::Transport)));
        assert_eq!(error, InboxState::Error(ApiErrorKind::Transport));
        assert!(error.reason().is_some() && InboxState::List.reason().is_none());
    }

    #[test]
    fn the_inbox_says_when_it_is_cut() {
        let mut inbox = Inbox::default();
        assert_eq!(inbox.cut_line(), None);
        inbox.more_flows = true;
        assert!(inbox.cut_line().unwrap().contains("first 50 flows"));
        inbox.more_runs = true;
        assert!(inbox.cut_line().unwrap().contains("16 waiting runs"));
    }
}
