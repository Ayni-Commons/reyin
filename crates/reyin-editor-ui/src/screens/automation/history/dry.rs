//! The dry run panel: a sample message, a Run button, and the steps with their states.
//! A dry run goes through the flow's steps without printing or sending anything. The panel is the
//! only place that starts a run, and it can only start a dry one.
//!
//! The sample field holds what the person typed only until Run is pressed: the model clears it
//! before the call goes out (test `the_sample_is_gone_after_submit`).

use super::detail::{StepsList, tone_of};
use dioxus::prelude::*;
use reyin_editor_core::screens::automation::history::{SamplePayload, dry_state_sentence};
use reyin_editor_core::screens::automation::history_model::{
    DRY_PROMISE, DRY_RESULT_NOTE, DryFailure, DryModel, DryPhase, HistoryAction,
};

/// The panel, in whatever phase the model is in (not drawn when closed).
#[component]
pub(crate) fn DryPanel(dry: DryModel, on_event: EventHandler<HistoryAction>) -> Element {
    let phase = dry.phase();
    if phase == DryPhase::Closed {
        return rsx! {};
    }
    let max_kib = SamplePayload::MAX_BYTES / 1024;
    // Dynamic ids, so a test can find the elements (a static one lives in the template).
    let (panel_id, sample_id) = ("hist-dry", "hist-sample");
    rsx! {
        section {
            id: "{panel_id}",
            class: "hist-dry",
            "aria-label": "Dry run",
            onkeydown: move |e| {
                if e.key() == Key::Escape {
                    e.prevent_default();
                    on_event.call(HistoryAction::CloseDry);
                }
            },
            h4 { class: "inb-card-title", "Dry run" }
            p { class: "screen-note", "{DRY_PROMISE}" }
            match phase {
                DryPhase::Input => rsx! {
                    label { class: "hist-sample-label", r#for: "{sample_id}",
                        "Sample message (optional)"
                    }
                    p { class: "screen-note",
                        "A JSON object of at most {max_kib} KiB, as the shop would send it. The editor does not keep it once you press Run."
                    }
                    textarea {
                        id: "{sample_id}",
                        class: "hist-sample",
                        rows: "6",
                        spellcheck: "false",
                        autocomplete: "off",
                        value: "{dry.sample()}",
                        oninput: move |e| on_event.call(HistoryAction::EditSample(e.value())),
                    }
                    if let Some(problem) = dry.problem() {
                        p { class: "hist-problem", role: "alert", "{problem.sentence()}" }
                    }
                    div { class: "flow-actions",
                        button {
                            id: "hist-dry-run",
                            class: "primary",
                            r#type: "button",
                            onclick: move |_| on_event.call(HistoryAction::RunDry),
                            "Run the dry run"
                        }
                        button {
                            id: "hist-dry-close",
                            class: "text-button",
                            r#type: "button",
                            onclick: move |_| on_event.call(HistoryAction::CloseDry),
                            "Close"
                        }
                    }
                },
                DryPhase::Starting => rsx! {
                    p { class: "screen-note", role: "status", "Starting the dry run\u{2026}" }
                },
                DryPhase::Watching | DryPhase::Finished | DryPhase::Stalled => rsx! {
                    DryResult { dry: dry.clone(), on_event }
                },
                DryPhase::Failed(failure) => rsx! {
                    div { class: "hub-error", role: "alert",
                        p { "{failure.sentence()}" }
                        div { class: "flow-actions",
                            if failure != DryFailure::FlowOff {
                                button {
                                    id: "hist-dry-again",
                                    class: "primary",
                                    r#type: "button",
                                    onclick: move |_| on_event.call(HistoryAction::EditAgain),
                                    "Try again"
                                }
                            }
                            button {
                                id: "hist-dry-close",
                                class: "text-button",
                                r#type: "button",
                                onclick: move |_| on_event.call(HistoryAction::CloseDry),
                                "Close"
                            }
                        }
                    }
                },
                DryPhase::Closed => rsx! {},
            }
        }
    }
}

/// The result of a dry run that has started.
#[component]
fn DryResult(dry: DryModel, on_event: EventHandler<HistoryAction>) -> Element {
    let state = dry.state();
    let phase = dry.phase();
    rsx! {
        div { class: "conn-chips", role: "status",
            span { class: "chip chip-{tone_of(state)}", "{state.label()}" }
            if phase == DryPhase::Watching {
                span { class: "screen-note", "Running\u{2026}" }
            }
        }
        p { class: "hist-state-sentence", "{dry_state_sentence(state)}" }
        if phase == DryPhase::Stalled {
            p { class: "screen-note",
                "This dry run is still going after two minutes. Reyin has stopped asking; it appears in the run list when it ends."
            }
        }
        if dry.stale() {
            p { class: "screen-note", "The latest read failed, so this may be out of date." }
        }
        if let Some(detail) = dry.detail() {
            if !detail.steps.is_empty() {
                StepsList { steps: detail.steps.clone() }
            }
        }
        if phase == DryPhase::Finished {
            p { class: "hist-promise", "{DRY_RESULT_NOTE}" }
        }
        div { class: "flow-actions",
            if phase != DryPhase::Watching {
                button {
                    id: "hist-dry-another",
                    class: "primary",
                    r#type: "button",
                    onclick: move |_| on_event.call(HistoryAction::OpenDry),
                    "Try another sample"
                }
            }
            button {
                id: "hist-dry-close",
                class: "text-button",
                r#type: "button",
                onclick: move |_| on_event.call(HistoryAction::CloseDry),
                "Close"
            }
        }
    }
}
