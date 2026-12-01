//! Tests of the answer buttons: which buttons a waiting run offers, what a press sends
//! (the run's id and nothing else), what the line under the buttons says for each way an answer can
//! end, and that engine text in that line is inert.

use super::{AnswerEvent, AnswerView, answer};
use crate::corpus_harness::assert_corpus_inert;
use dioxus::dioxus_core::Mutations;
use dioxus::prelude::*;
use reyin_editor_core::screens::automation::answers::{
    AnswerCall, AnswerDone, AnswerKind, AnswerOutcome, AnswerPhase, NotNow, answer_choices,
};
use reyin_editor_core::screens::automation::history::{Awaiting, RunId};
use reyin_editor_core::screens::automation::hub::RunState;
use reyin_editor_core::screens::fakes::FakeAutomationApi;
use reyin_editor_core::screens::{ApiError, ApiErrorKind, AutomationApi};
use std::rc::Rc;

fn run() -> RunId {
    RunId::new("run-1".to_owned())
}

fn hold(word: &str) -> Awaiting {
    Awaiting::from_parts(word, Some("print"), Some(12))
}

#[derive(Props, Clone)]
struct View {
    state: RunState,
    awaiting: Option<Awaiting>,
    phase: AnswerPhase,
}

impl PartialEq for View {
    fn eq(&self, other: &Self) -> bool {
        self.state == other.state && self.awaiting == other.awaiting && self.phase == other.phase
    }
}

fn view(props: View) -> Element {
    let choices = answer_choices(props.state, props.awaiting.as_ref()).expect("an answer");
    rsx! {
        AnswerView {
            id: "run-1",
            state: props.state,
            choices,
            phase: props.phase,
            on_event: |_| {},
        }
    }
}

fn render(state: RunState, awaiting: Option<Awaiting>, phase: AnswerPhase) -> String {
    let mut dom = VirtualDom::new_with_props(
        view,
        View {
            state,
            awaiting,
            phase,
        },
    );
    dom.rebuild_in_place();
    dioxus_ssr::render(&dom)
}

#[test]
fn the_buttons_follow_what_the_run_waits_for() {
    let cap = render(
        RunState::AwaitingConfirmation,
        Some(hold("cap")),
        AnswerPhase::Ready,
    );
    assert!(cap.contains("Print this run"), "{cap}");
    assert!(cap.contains("Reject this run"), "{cap}");
    assert!(!cap.contains("Try the step again"), "{cap}");
    for word in ["paused", "quarantined"] {
        let held = render(
            RunState::AwaitingConfirmation,
            Some(hold(word)),
            AnswerPhase::Ready,
        );
        assert!(!held.contains("Print this run"), "{word}: {held}");
        assert!(held.contains("Reject this run"), "{word}: {held}");
    }
    let interrupted = render(RunState::Interrupted, None, AnswerPhase::Ready);
    assert!(interrupted.contains("Try the step again"), "{interrupted}");
    assert!(interrupted.contains("Skip the step"), "{interrupted}");
    assert!(interrupted.contains("Stop this run"), "{interrupted}");
    assert!(!interrupted.contains("Print this run"), "{interrupted}");
    // Only an interrupted run is offered a skip.
    assert!(!cap.contains("Skip"), "{cap}");
    // No button names running it again or a live run.
    for html in [&cap, &interrupted] {
        for banned in ["Run again", "live run"] {
            assert!(!html.contains(banned), "{banned}: {html}");
        }
    }
}

#[test]
fn a_run_the_service_does_not_hold_offers_no_button() {
    let html = render(RunState::AwaitingConfirmation, None, AnswerPhase::Ready);
    assert!(!html.contains("<button"), "{html}");
    assert!(html.contains("no longer holds"), "{html}");
}

#[test]
fn every_way_an_answer_ends_has_a_line() {
    let done = AnswerDone {
        state: RunState::Running,
        awaiting: None,
        batches_untouched: false,
    };
    let cases = [
        (AnswerPhase::Working, "Working"),
        (
            AnswerPhase::Finished(AnswerKind::Confirm, done),
            "Confirmed. The run is now running.",
        ),
        (AnswerPhase::Declined, "Not confirmed"),
        (AnswerPhase::NotNow(NotNow::Paused), "Automation is paused"),
        (
            AnswerPhase::Failed(ApiError::new(ApiErrorKind::UnknownOutcome)),
            "Press it again to repeat it safely",
        ),
    ];
    for (phase, want) in cases {
        let html = render(RunState::AwaitingConfirmation, Some(hold("cap")), phase);
        assert!(html.contains(want), "{want}: {html}");
    }
    // After the service took an answer the buttons go: the run is not waiting any more.
    let finished = render(
        RunState::AwaitingConfirmation,
        Some(hold("cap")),
        AnswerPhase::Finished(
            AnswerKind::Stop,
            AnswerDone {
                state: RunState::Cancelled,
                awaiting: None,
                batches_untouched: false,
            },
        ),
    );
    assert!(!finished.contains("<button"), "{finished}");
    // While an answer is running the buttons wait.
    let working = render(
        RunState::AwaitingConfirmation,
        Some(hold("cap")),
        AnswerPhase::Working,
    );
    assert!(working.contains("disabled"), "{working}");
}

#[test]
fn a_step_name_in_the_line_is_inert() {
    assert_corpus_inert("AnswerDone.awaiting.step (line)", |text| {
        VirtualDom::new_with_props(
            view,
            View {
                state: RunState::AwaitingConfirmation,
                awaiting: Some(hold("cap")),
                phase: AnswerPhase::Finished(
                    AnswerKind::Confirm,
                    AnswerDone {
                        state: RunState::AwaitingConfirmation,
                        awaiting: Some(Awaiting {
                            hold: reyin_editor_core::screens::automation::history::Hold::Cap,
                            step: Some(text),
                            labels: Some(3),
                        }),
                        batches_untouched: false,
                    },
                ),
            },
        )
    });
}

// ---- what a press sends ----------------------------------------------------------------------------

#[derive(Props, Clone)]
struct Drive {
    api: Rc<FakeAutomationApi>,
    events: Vec<AnswerEvent>,
}

impl PartialEq for Drive {
    fn eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.api, &other.api) && self.events == other.events
    }
}

fn drive(props: Drive) -> Element {
    let phase = use_signal(|| AnswerPhase::Ready);
    use_hook(|| {
        let api: Rc<dyn AutomationApi> = props.api.clone();
        let events = props.events.clone();
        spawn(async move {
            for event in events {
                answer(&api, phase, &run(), event).await;
            }
        });
    });
    rsx! {
        AnswerView {
            id: "run-1",
            state: RunState::AwaitingConfirmation,
            choices: answer_choices(RunState::AwaitingConfirmation, Some(&hold("cap"))).expect("choices"),
            phase: phase(),
            on_event: |_| {},
        }
    }
}

fn settle(api: &Rc<FakeAutomationApi>, events: Vec<AnswerEvent>) -> String {
    let mut dom = VirtualDom::new_with_props(
        drive,
        Drive {
            api: api.clone(),
            events,
        },
    );
    dom.rebuild_in_place();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    runtime.block_on(async {
        for _ in 0..20 {
            let _ = tokio::time::timeout(std::time::Duration::from_millis(5), dom.wait_for_work())
                .await;
            dom.render_immediate(&mut Mutations::default());
        }
    });
    dioxus_ssr::render(&dom)
}

#[test]
fn a_press_sends_the_run_id_and_nothing_else() {
    let api = Rc::new(FakeAutomationApi::new());
    let html = settle(&api, vec![AnswerEvent::Confirm]);
    // The fake's call log holds the run id only: `confirm_run(&RunId)` takes no other argument.
    assert_eq!(api.answers().calls(), [AnswerCall::Confirm(run())]);
    assert!(html.contains("Confirmed."), "{html}");
    let api = Rc::new(FakeAutomationApi::new());
    settle(
        &api,
        vec![AnswerEvent::Retry, AnswerEvent::Skip, AnswerEvent::Stop],
    );
    assert_eq!(
        api.answers().calls(),
        [
            AnswerCall::Retry(run()),
            AnswerCall::Skip(run()),
            AnswerCall::Stop(run())
        ]
    );
}

#[test]
fn a_declined_dialog_says_so_and_a_failure_says_what_kind() {
    let api = Rc::new(FakeAutomationApi::new());
    api.answers()
        .script(|s| s.outcome = AnswerOutcome::Declined);
    let html = settle(&api, vec![AnswerEvent::Confirm]);
    assert!(
        html.contains("Not confirmed, so nothing was changed"),
        "{html}"
    );
    let api = Rc::new(FakeAutomationApi::new());
    api.answers()
        .script(|s| s.failing = Some(ApiError::new(ApiErrorKind::Transport)));
    let html = settle(&api, vec![AnswerEvent::Confirm]);
    assert!(html.contains(ApiErrorKind::Transport.sentence()), "{html}");
}

// ---- the confirmation inbox end to end on the hostile fake ---------------------------------

#[test]
fn every_answer_of_a_hostile_run_sends_the_id_only_and_draws_no_markup() {
    use reyin_editor_core::screens::corpus::XSS_CORPUS;
    for index in 0..XSS_CORPUS.len() {
        // Print, Try again and Stop each send the run's id and nothing else, in the order pressed.
        let api = Rc::new(FakeAutomationApi::hostile(index));
        let html = settle(
            &api,
            vec![AnswerEvent::Confirm, AnswerEvent::Retry, AnswerEvent::Stop],
        );
        assert_eq!(
            api.answers().calls(),
            [
                AnswerCall::Confirm(run()),
                AnswerCall::Retry(run()),
                AnswerCall::Stop(run())
            ],
            "#{index}"
        );
        for banned in ["<script", "<img", "<svg", "<iframe", "<style", "<a href"] {
            assert!(!html.contains(banned), "{banned} #{index}: {html}");
        }
        // Declined, cancelled, a window the gate refused (the cool-down) and a run that changed: each
        // has its own line, and none of them says "confirmed".
        for (outcome, line) in [
            (
                AnswerOutcome::Declined,
                "Not confirmed, so nothing was changed",
            ),
            (
                AnswerOutcome::NotNow(NotNow::Paused),
                "Automation is paused",
            ),
        ] {
            let api = Rc::new(FakeAutomationApi::hostile(index));
            api.answers().script(|s| s.outcome = outcome.clone());
            let html = settle(&api, vec![AnswerEvent::Confirm]);
            assert!(html.contains(line), "#{index} {line}: {html}");
            assert!(!html.contains("Confirmed."), "#{index}: {html}");
        }
    }
    // A second Approve inside the cool-down: the host answers `dialog_busy` and the screen says so.
    let api = Rc::new(FakeAutomationApi::new());
    api.answers()
        .script(|s| s.failing = Some(ApiError::dialog_busy()));
    let html = settle(&api, vec![AnswerEvent::Confirm]);
    assert!(html.contains(ApiError::DIALOG_BUSY_SENTENCE), "{html}");
    // A run that changed during the window is refused before anything is sent: the line is the
    // "look again" one and the call log holds the one attempt.
    let api = Rc::new(FakeAutomationApi::new());
    api.answers()
        .script(|s| s.outcome = AnswerOutcome::NotNow(NotNow::Changed));
    let html = settle(&api, vec![AnswerEvent::Confirm]);
    assert!(
        html.contains("This run changed while you were deciding"),
        "{html}"
    );
    assert!(!html.contains("Confirmed."), "{html}");
    assert_eq!(api.answers().calls(), [AnswerCall::Confirm(run())]);
}
