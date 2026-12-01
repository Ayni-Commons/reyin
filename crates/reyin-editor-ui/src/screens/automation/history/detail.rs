//! One run in detail: the state in words, why it failed, what a waiting run waits for,
//! the steps with their tries, the batches it made and the excerpt when the service returned one.
//! The only buttons are the answer panel of a run that waits for you (print it, try the step again,
//! stop it: `answer.rs`); there is no run again and no live run.

use super::super::answer::AnswerPanel;
use dioxus::prelude::*;
use reyin_editor_core::screens::DisplayText;
use reyin_editor_core::screens::automation::history::{
    Awaiting, BatchRow, Hold, RunMode, StepRow, state_sentence, state_tone,
};
use reyin_editor_core::screens::automation::history_model::{EXCERPT_NOTE, HistoryAction, OpenRun};
use reyin_editor_core::screens::automation::hub::{RunState, format_utc};

/// The steps of a run (or of a dry run), in order.
#[component]
pub(crate) fn StepsList(steps: Vec<StepRow>) -> Element {
    rsx! {
        ol { class: "hist-steps", "aria-label": "Steps",
            for (index , step) in steps.iter().enumerate() {
                li { key: "{index}", class: "hist-step",
                    div { class: "hist-step-line",
                        span { class: "screen-text hist-step-id", "{step.id}" }
                        span { class: "chip chip-{step.state.tone()}", "{step.state.label()}" }
                        if step.attempts > 0 {
                            span { class: "screen-note",
                                if step.attempts == 1 {
                                    "1 try"
                                } else {
                                    "{step.attempts} tries"
                                }
                            }
                        }
                    }
                    if let Some(note) = step.note() {
                        p { class: "screen-note", "{note}" }
                    }
                }
            }
        }
    }
}

/// The batches a run made.
#[component]
fn BatchesList(batches: Vec<BatchRow>) -> Element {
    rsx! {
        section { class: "inb-card", "aria-label": "Batches",
            h4 { class: "inb-card-title", "Batches" }
            ul { class: "hist-batches",
                for (index , batch) in batches.iter().enumerate() {
                    li { key: "{index}",
                        span { class: "screen-text hist-step-id", "{batch.id}" }
                        " "
                        span { class: "screen-note", "{batch.state.sentence()}" }
                    }
                }
            }
        }
    }
}

/// What a waiting run waits for, as the service reports it. Facts only: nothing here answers it.
#[component]
fn AwaitingBlock(awaiting: Awaiting) -> Element {
    let line = awaiting.labels_line();
    rsx! {
        section { class: "hist-awaiting", "aria-label": "What this run waits for",
            p { "{awaiting.hold.sentence()}" }
            if awaiting.hold == Hold::Cap {
                if let Some(step) = &awaiting.step {
                    p { class: "screen-note",
                        "Held at step "
                        span { class: "screen-text", "{step}" }
                        "."
                    }
                }
                if let Some(labels) = awaiting.labels {
                    p { class: "screen-note",
                        if labels == 1 {
                            "That step would print 1 label."
                        } else {
                            "That step would print {labels} labels."
                        }
                    }
                } else if !line.is_empty() {
                    p { class: "screen-note", "{line}" }
                }
            }
        }
    }
}

/// The excerpt, as text.
#[component]
fn ExcerptBlock(excerpt: DisplayText) -> Element {
    rsx! {
        section { class: "inb-card", "aria-label": "Shape of the message",
            h4 { class: "inb-card-title", "Shape of the message" }
            p { class: "screen-note", "{EXCERPT_NOTE}" }
            p { class: "screen-text hist-excerpt", "{excerpt}" }
        }
    }
}

/// The open run.
#[component]
pub(crate) fn DetailPane(
    flow_name: DisplayText,
    run: OpenRun,
    on_event: EventHandler<HistoryAction>,
) -> Element {
    let state = run.state();
    let started = run
        .row
        .started_at
        .map_or_else(|| "Time not reported".to_owned(), format_utc);
    let took = run.row.took_words();
    let problem = run.row.problem_line().filter(|_| state.is_bad());
    rsx! {
        section { class: "hist-detail", "aria-label": "Run detail",
            div { class: "hub-bar",
                button {
                    id: "hist-back",
                    class: "text-button",
                    r#type: "button",
                    onclick: move |_| on_event.call(HistoryAction::CloseRun),
                    "\u{2190} Back to the runs"
                }
            }
            h3 { class: "conn-detail-title screen-text", "{flow_name}" }
            div { class: "conn-chips",
                span { class: "chip chip-{reyin_editor_core::screens::automation::history::state_tone(state)}", "{state.label()}" }
                span { class: "screen-note",
                    "{started}"
                    if let Some(took) = took {
                        " \u{b7} took {took}"
                    }
                }
            }
            p { class: "hist-state-sentence", "{state_sentence(state)}" }
            if let Some(problem) = problem {
                p { class: "hist-problem", "{problem}" }
            }
            if state == RunState::AwaitingConfirmation {
                if let Some(awaiting) = run.detail.as_ref().and_then(|d| d.awaiting.clone()) {
                    AwaitingBlock { awaiting }
                }
            }
            if matches!(state, RunState::AwaitingConfirmation | RunState::Interrupted) {
                // The run is read again once the service took an answer, so the state shown is the
                // service's own.
                AnswerPanel {
                    key: "{run.row.id.as_str()}",
                    run: run.row.id.clone(),
                    state,
                    awaiting: run.detail.as_ref().and_then(|d| d.awaiting.clone()),
                    on_done: move |id| on_event.call(HistoryAction::OpenRun(id)),
                }
            }
            dl { class: "conn-facts",
                dt { "Started by" }
                dd {
                    "{run.row.trigger.label()}"
                    if run.row.mode == RunMode::Dry {
                        " "
                        span { class: "chip chip-info", "Dry run" }
                        " It printed and sent nothing."
                    }
                }
            }
            if let Some(error) = run.error {
                div { class: "hub-error", role: "alert",
                    p { "{error.sentence()}" }
                    button {
                        class: "primary",
                        r#type: "button",
                        onclick: {
                            let id = run.row.id.clone();
                            move |_| on_event.call(HistoryAction::OpenRun(id.clone()))
                        },
                        "Try again"
                    }
                }
            } else if let Some(detail) = &run.detail {
                if run.stale {
                    p { class: "screen-note", role: "status", "The latest read failed, so this may be out of date." }
                }
                if detail.steps.is_empty() {
                    p { class: "screen-note", "The service reports no steps for this run." }
                } else {
                    StepsList { steps: detail.steps.clone() }
                }
                if !detail.batches.is_empty() {
                    BatchesList { batches: detail.batches.clone() }
                }
            } else {
                p { class: "screen-note", role: "status", "Reading the steps\u{2026}" }
            }
            if let Some(excerpt) = run.row.excerpt.clone() {
                ExcerptBlock { excerpt }
            }
        }
    }
}

/// The tone class of a state, for the list.
pub(crate) fn tone_of(state: RunState) -> &'static str {
    state_tone(state)
}
