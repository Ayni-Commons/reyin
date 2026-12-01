//! The runs of the chosen flow: a table, newest first, with the time, who started the run,
//! the result, how long it took and one line about what went wrong. A page is 25 runs; "Show older
//! runs" reads the next; the screen keeps at most 1,000 and says when older ones are not loaded.
//! The history has no run for a message the service ignored as a repeat, so no such row is drawn.

use super::detail::tone_of;
use dioxus::prelude::*;
use reyin_editor_core::screens::automation::history::{RunMode, RunRow};
use reyin_editor_core::screens::automation::history_model::{
    DRY_NOTE, HistoryAction, RUNS_CAPPED, RUNS_WINDOW, RunsModel, RunsState, row_step,
};
use reyin_editor_core::screens::automation::hub::format_utc;
use std::rc::Rc;

/// The time of a run as the first cell says it.
fn time_text(row: &RunRow) -> String {
    row.started_at
        .map_or_else(|| "Time not reported".to_owned(), format_utc)
}

/// The run table of one flow.
#[component]
pub(crate) fn RunsPane(runs: RunsModel, on_event: EventHandler<HistoryAction>) -> Element {
    let state = runs.state();
    let reason = state.reason();
    let more = runs.next().is_some();
    let capped = runs.capped();
    let window = runs.window_reached();
    let mut handles = use_signal(Vec::<Option<Rc<MountedData>>>::new);
    let count = runs.rows().len();
    rsx! {
        section { class: "inb-log", "aria-label": "Runs",
            match state {
                RunsState::Loading => rsx! {
                    p { class: "screen-note", role: "status",
                        if let Some(reason) = &reason {
                            "{reason}"
                        }
                    }
                },
                RunsState::Empty => rsx! {
                    p { class: "hub-empty",
                        if let Some(reason) = &reason {
                            "{reason}"
                        }
                    }
                },
                RunsState::Error(_) => rsx! {
                    div { class: "hub-error", role: "alert",
                        p {
                            if let Some(reason) = &reason {
                                "{reason}"
                            }
                        }
                        button {
                            class: "primary",
                            r#type: "button",
                            onclick: move |_| on_event.call(HistoryAction::ReloadRuns),
                            "Try again"
                        }
                    }
                },
                RunsState::Rows => rsx! {},
            }
            if count > 0 {
                div { class: "flow-table-wrap",
                    table { class: "flow-table", "aria-label": "Runs, newest first",
                        thead {
                            tr {
                                th { scope: "col", "Time" }
                                th { scope: "col", "Started by" }
                                th { scope: "col", "Result" }
                                th { scope: "col", "Took" }
                                th { scope: "col", "What happened" }
                            }
                        }
                        tbody {
                            for (index , row) in runs.rows().iter().enumerate() {
                                RunLine {
                                    key: "{index}",
                                    row: row.clone(),
                                    index,
                                    on_event,
                                    on_mounted: move |(at, data): (usize, Rc<MountedData>)| {
                                        let mut list = handles.write();
                                        if list.len() <= at {
                                            list.resize(at + 1, None);
                                        }
                                        list[at] = Some(data);
                                    },
                                    on_arrow: move |(at, key): (usize, String)| {
                                        if let Some(to) = row_step(count, at, &key)
                                            && let Some(Some(target)) = handles.peek().get(to).cloned()
                                        {
                                            spawn(async move {
                                                let _ = target.set_focus(true).await;
                                            });
                                        }
                                    },
                                }
                            }
                        }
                    }
                }
                if runs.rows().iter().any(|r| r.mode == RunMode::Unknown) {
                    p { class: "screen-note", "{DRY_NOTE}" }
                }
            }
            if more {
                button {
                    id: "hist-runs-more",
                    class: "text-button",
                    r#type: "button",
                    onclick: move |_| on_event.call(HistoryAction::MoreRuns),
                    "Show older runs"
                }
            }
            if capped {
                p { class: "screen-note", role: "status", "{RUNS_CAPPED}" }
            }
            if window {
                p { class: "screen-note", role: "status", "{RUNS_WINDOW}" }
            }
        }
    }
}

/// One run of the table: the time is the button that opens it.
#[component]
fn RunLine(
    row: RunRow,
    index: usize,
    on_event: EventHandler<HistoryAction>,
    on_mounted: EventHandler<(usize, Rc<MountedData>)>,
    on_arrow: EventHandler<(usize, String)>,
) -> Element {
    let time = time_text(&row);
    let label = format!("Open the run from {time} (row {})", index + 1);
    let button_id = format!("hist-run-{index}");
    let (click_id, key_id) = (row.id.clone(), row.id.clone());
    let took = row.took_words();
    let problem = row.problem_line().filter(|_| row.state.is_bad());
    rsx! {
        tr {
            td {
                button {
                    id: "{button_id}",
                    class: "text-button hist-run-open",
                    r#type: "button",
                    "aria-label": "{label}",
                    onmounted: move |e| on_mounted.call((index, e.data())),
                    onclick: move |_| on_event.call(HistoryAction::OpenRun(click_id.clone())),
                    onkeydown: move |e| {
                        if e.key() == Key::Enter || e.key() == Key::Character(" ".to_owned()) {
                            e.prevent_default();
                            on_event.call(HistoryAction::OpenRun(key_id.clone()));
                            return;
                        }
                        let key = e.key().to_string();
                        if matches!(key.as_str(), "ArrowDown" | "ArrowUp" | "Home" | "End") {
                            e.prevent_default();
                            on_arrow.call((index, key));
                        }
                    },
                    "{time}"
                }
            }
            td {
                "{row.trigger.label()}"
                if row.mode == RunMode::Dry {
                    " "
                    span { class: "chip chip-info", "Dry run" }
                }
            }
            td {
                span { class: "chip chip-{tone_of(row.state)}", "{row.state.label()}" }
            }
            td {
                if let Some(took) = took {
                    "{took}"
                } else {
                    "\u{2013}"
                }
            }
            td {
                if let Some(problem) = problem {
                    p { class: "flow-problem", "{problem}" }
                }
            }
        }
    }
}
