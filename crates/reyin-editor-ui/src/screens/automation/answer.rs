//! The answer buttons of a run that waits for you: Print this run, Try the step again,
//! Skip the step, Stop. They replace the pointer lines of the import wizard.
//!
//! Two layers, as every screen of this workspace:
//!
//! * [`AnswerView`] draws what it is given (the choices the run offers and the phase of the last
//!   answer) and reports a click as an [`AnswerEvent`]. It holds no API.
//! * [`AnswerPanel`] owns the phase and turns an event into the call of the installed host's
//!   [`AutomationApi`](reyin_editor_core::screens::AutomationApi).
//!
//! **What a click can do.** Print, Try again and Skip each open the operating system's own dialog, built
//! by the host from what it read about the run; a click on the page only asks for that dialog. The
//! buttons pass the run's id and nothing else: no count, step or hash. Stop is not confirmed and is
//! listed (`UNCONFIRMED_MUTATIONS`). A button the service would refuse is not drawn
//! ([`answer_choices`]).

use crate::host;
use dioxus::prelude::*;
use reyin_editor_core::screens::automation::answers::{
    AnswerChoices, AnswerKind, AnswerPhase, answer_choices,
};
use reyin_editor_core::screens::automation::history::{Awaiting, RunId};
use reyin_editor_core::screens::automation::hub::RunState;
use reyin_editor_core::screens::{AutomationApi, display_text};
use std::rc::Rc;

/// What the person pressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AnswerEvent {
    /// Print the run (opens the native dialog).
    Confirm,
    /// Try the interrupted step again (opens the native dialog).
    Retry,
    /// Skip the interrupted step (opens the native dialog).
    Skip,
    /// Stop the run.
    Stop,
}

impl AnswerEvent {
    const fn kind(self) -> AnswerKind {
        match self {
            Self::Confirm => AnswerKind::Confirm,
            Self::Retry => AnswerKind::Retry,
            Self::Skip => AnswerKind::Skip,
            Self::Stop => AnswerKind::Stop,
        }
    }
}

/// The buttons and the line under them.
#[component]
pub(crate) fn AnswerView(
    id: String,
    state: RunState,
    choices: AnswerChoices,
    phase: AnswerPhase,
    on_event: EventHandler<AnswerEvent>,
) -> Element {
    let busy = phase.busy();
    let line = phase.line();
    let stop_word = if state == RunState::AwaitingConfirmation {
        "Reject this run"
    } else {
        "Stop this run"
    };
    // Once the service took the answer the buttons go: the run is not waiting any more.
    let offer = !phase.finished();
    let (confirm_id, retry_id, skip_id, stop_id, line_id) = (
        format!("ans-{id}-confirm"),
        format!("ans-{id}-retry"),
        format!("ans-{id}-skip"),
        format!("ans-{id}-stop"),
        format!("ans-{id}-line"),
    );
    rsx! {
        div { class: "ans", "aria-label": "Answer this run",
            p { class: "screen-note ans-note", "{choices.note}" }
            if offer {
                div { class: "flow-actions",
                    if choices.confirm {
                        button {
                            id: "{confirm_id}",
                            class: "primary",
                            r#type: "button",
                            disabled: busy,
                            onclick: move |_| on_event.call(AnswerEvent::Confirm),
                            "Print this run\u{2026}"
                        }
                    }
                    if choices.retry {
                        button {
                            id: "{retry_id}",
                            class: "primary",
                            r#type: "button",
                            disabled: busy,
                            onclick: move |_| on_event.call(AnswerEvent::Retry),
                            "Try the step again\u{2026}"
                        }
                    }
                    if choices.skip {
                        button {
                            id: "{skip_id}",
                            class: "text-button",
                            r#type: "button",
                            disabled: busy,
                            onclick: move |_| on_event.call(AnswerEvent::Skip),
                            "Skip the step\u{2026}"
                        }
                    }
                    if choices.stop {
                        button {
                            id: "{stop_id}",
                            class: "text-button",
                            r#type: "button",
                            disabled: busy,
                            onclick: move |_| on_event.call(AnswerEvent::Stop),
                            "{stop_word}"
                        }
                    }
                }
            }
            if let Some(line) = line {
                p { id: "{line_id}", class: "ans-line", role: "status", "{line}" }
            }
        }
    }
}

/// Make one answer and show how it ended. `true` when the service took it. One answer at a time:
/// a press while one is running does nothing.
pub(crate) async fn answer(
    api: &Rc<dyn AutomationApi>,
    mut phase: Signal<AnswerPhase>,
    run: &RunId,
    event: AnswerEvent,
) -> bool {
    if phase.peek().busy() {
        return false;
    }
    phase.set(AnswerPhase::Working);
    let result = match event {
        AnswerEvent::Confirm => api.confirm_run(run).await,
        AnswerEvent::Retry => api.retry_run(run).await,
        AnswerEvent::Skip => api.skip_run(run).await,
        AnswerEvent::Stop => api.stop_run(run).await,
    };
    let next = AnswerPhase::from_result(event.kind(), result);
    let done = next.finished();
    phase.set(next);
    done
}

/// The answer buttons of the run `run`, in `state` with what it `awaiting`; `on_done` is called with
/// the run's id when the service took an answer (the screen reads the run or the list again).
#[component]
pub(crate) fn AnswerPanel(
    run: RunId,
    state: RunState,
    awaiting: Option<Awaiting>,
    on_done: EventHandler<RunId>,
) -> Element {
    let api = use_hook(|| host::installed().map(|h| h.automation));
    let phase = use_signal(|| AnswerPhase::Ready);
    let Some(choices) = answer_choices(state, awaiting.as_ref()) else {
        return rsx! {};
    };
    // A DOM id from the run's id: letters, digits and dashes only (an id is a service's text).
    let id: String = display_text(run.as_str(), 40)
        .as_str()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let for_run = run.clone();
    rsx! {
        AnswerView {
            id,
            state,
            choices,
            phase: phase(),
            on_event: move |event: AnswerEvent| {
                let Some(api) = api.clone() else {
                    return;
                };
                let run = for_run.clone();
                spawn(async move {
                    if answer(&api, phase, &run, event).await {
                        on_done.call(run);
                    }
                });
            },
        }
    }
}

#[cfg(test)]
mod tests;
