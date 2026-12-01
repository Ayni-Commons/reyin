//! The confirmation inbox (mockup P-28, UI plan 3.6): the runs that wait for you, each with
//! the flow, what it waits for and the answer buttons. The host composes the list from `flow.list`,
//! `flow.history` and `flow.run_status` (at most 50 flows and 16 runs, and the screen says when it
//! cut); a run that waits shows up here only after Refresh or when the screen is opened.
//!
//! * [`InboxView`] draws a state, a list and a note, and reports a click as an [`InboxEvent`].
//! * [`InboxPanel`] reads through the installed host's [`AutomationApi`] and gives each row an
//!   [`AnswerPanel`](super::answer::AnswerPanel).
//!
//! The flow's name and a held step are `DisplayText`; every other word is fixed.

use super::answer::AnswerPanel;
use crate::host;
use dioxus::prelude::*;
use reyin_editor_core::screens::automation::answers::{Inbox, InboxState, WaitingRun};
use reyin_editor_core::screens::automation::history::RunId;
use reyin_editor_core::screens::automation::hub::{RunState, format_utc};
use reyin_editor_core::screens::{ApiError, AutomationApi};
use std::rc::Rc;

/// What the person did on the inbox.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum InboxEvent {
    /// Read the list again.
    Refresh,
    /// The service took an answer for this run.
    Answered(RunId),
}

/// One waiting run.
#[component]
fn WaitingRow(run: WaitingRun, index: usize, on_event: EventHandler<InboxEvent>) -> Element {
    let started = run
        .started_at
        .map_or_else(|| "Time not reported".to_owned(), format_utc);
    let wait = match (run.state, &run.awaiting) {
        (RunState::Interrupted, _) => "Interrupted: the service stopped while it was working.",
        (_, Some(a)) => a.hold.sentence(),
        _ => "Waiting for you.",
    };
    let position = index + 1;
    rsx! {
        li { class: "ans-row", "aria-label": "Waiting run {position}",
            div { class: "ans-row-head",
                span { class: "screen-text ans-flow", "{run.flow}" }
                span { class: "chip chip-{reyin_editor_core::screens::automation::history::state_tone(run.state)}",
                    "{run.state.label()}"
                }
                span { class: "screen-note", "{started}" }
            }
            p { class: "screen-note", "{wait}" }
            if let Some(awaiting) = &run.awaiting {
                if let Some(step) = &awaiting.step {
                    p { class: "ans-fact",
                        "Waiting at step "
                        span { class: "screen-text hist-step-id", "{step}" }
                        if let Some(labels) = awaiting.labels {
                            ": up to {labels} labels. A later step may ask again."
                        } else {
                            ": the service does not say how many labels."
                        }
                    }
                }
            }
            AnswerPanel {
                run: run.run.clone(),
                state: run.state,
                awaiting: run.awaiting.clone(),
                on_done: move |id| on_event.call(InboxEvent::Answered(id)),
            }
        }
    }
}

/// The inbox, drawn from what it is given.
#[component]
pub(crate) fn InboxView(
    state: InboxState,
    inbox: Inbox,
    note: Option<String>,
    on_event: EventHandler<InboxEvent>,
) -> Element {
    let reason = state.reason();
    let cut = inbox.cut_line();
    rsx! {
        section { class: "hub ans-inbox", "aria-label": "Awaiting confirmation",
            div { class: "hub-bar",
                h2 { class: "hub-title", "Awaiting confirmation" }
                button {
                    id: "inbox-refresh",
                    class: "text-button",
                    r#type: "button",
                    onclick: move |_| on_event.call(InboxEvent::Refresh),
                    "Refresh"
                }
            }
            p { class: "screen-note",
                "Runs wait here when they go over a print limit, or when the service stopped while they were working. Printing asks you in a window of its own."
            }
            if let Some(note) = note {
                p { class: "ans-line", role: "status", "{note}" }
            }
            match state {
                InboxState::Loading => rsx! {
                    p { class: "screen-note", role: "status", "{reason.unwrap_or_default()}" }
                },
                InboxState::Empty => rsx! {
                    p { class: "hub-empty", "{reason.unwrap_or_default()}" }
                },
                InboxState::Error(_) => rsx! {
                    div { class: "hub-error", role: "alert",
                        p { "{reason.unwrap_or_default()}" }
                        button {
                            class: "primary",
                            r#type: "button",
                            onclick: move |_| on_event.call(InboxEvent::Refresh),
                            "Try again"
                        }
                    }
                },
                InboxState::List => rsx! {
                    ul { class: "ans-rows", "aria-label": "Runs waiting for you",
                        for (index , run) in inbox.rows.iter().enumerate() {
                            // Keyed by the run, so a row that went away never hands its answer
                            // state to the row that moved up into its place.
                            WaitingRow {
                                key: "{run.run.as_str()}",
                                run: run.clone(),
                                index,
                                on_event,
                            }
                        }
                    }
                },
            }
            if let Some(cut) = cut {
                p { class: "screen-note", "{cut}" }
            }
        }
    }
}

type State = Signal<(InboxState, Inbox, Option<String>)>;

/// Read the inbox and show what came back.
async fn read(api: Rc<dyn AutomationApi>, mut state: State) {
    let result: Result<Inbox, ApiError> = api.awaiting_runs().await;
    let next = InboxState::of(&result);
    let keep = state.peek().2.clone();
    state.set((next, result.unwrap_or_default(), keep));
}

/// The inbox of the installed host: it reads when the screen appears and after each answer.
#[component]
pub(crate) fn InboxPanel() -> Element {
    let api = use_hook(|| host::installed().map(|h| h.automation));
    let mut state: State = use_signal(|| (InboxState::Loading, Inbox::default(), None));
    use_hook({
        let api = api.clone();
        move || {
            if let Some(api) = api {
                spawn(read(api, state));
            }
        }
    });
    let Some(api) = api else {
        return rsx! {};
    };
    let (shown, inbox, note) = state();
    rsx! {
        InboxView {
            state: shown,
            inbox,
            note,
            on_event: move |event: InboxEvent| {
                // After an answer the row went away or changed: say so, then read the list again.
                let note = matches!(event, InboxEvent::Answered(_))
                    .then(|| "The answer was taken. The list is read again.".to_owned());
                let kept = state.peek().clone();
                state.set((kept.0, kept.1, note));
                spawn(read(api.clone(), state));
            },
        }
    }
}

#[cfg(test)]
mod tests;
