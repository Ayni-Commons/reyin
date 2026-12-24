//! Step 5 of the batch job on screen: print, watch, pause and recover (mockup P-23).
//!
//! [`RunStepView`] draws a [`RunScreen`] and reports what the person did as a [`RunEvent`]. The
//! screen has no authority: the Print button, Continue after an interrupted run and Start of a
//! flow's batch only *ask* the host, and the host asks the person again in a window of the operating
//! system that the page cannot click. Every text from a file, a printer or a flow is a
//! `DisplayText`; ids and keys are numbers.
//!
//! The screen is one headline (what happened), the counts and the explanation, the buttons the state
//! offers, and the results: a paged list (at most 100 rows at a time, with Previous, Next and "Jump to
//! row"), filtered to "Failures only" on request. The list is a listbox the arrow keys move through.
//! A code (an error code, a pause reason this version has no sentence for) is only in a "Details"
//! disclosure.
//!
//! "Add to queue" is not drawn: it waits for the queue.

use super::FocusHeading;
use dioxus::prelude::*;
use reyin_editor_core::screens::DisplayText;
use reyin_editor_core::screens::batch::data_step::group_thousands;
use reyin_editor_core::screens::batch::preview_step::{Gate, PlanSummary};
use reyin_editor_core::screens::batch::run_step::{
    BatchRef, CONFIRM_LARGE_PRINTS, CheckedView, PauseKind, RESOLVE_OPTIONS, ResolvePick,
    RunFilter, RunLoad, RunPhase, RunRow, RunRowState, RunScreen, RunState, RunStatus, counts_line,
    explanation, failures_chip, headline, needs_large_confirmation, run_state,
    start_failure_sentence,
};

/// What the person did on the screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RunEvent {
    /// Back to step 4.
    Back,
    /// Leave the finished batch and start again from step 1.
    Close,
    /// The "I checked the printers and paper" box changed.
    LargeAck(bool),
    /// Print: the host asks the person in the operating system's window.
    Print,
    /// Pause the batch.
    Pause,
    /// Continue the paused batch.
    Resume,
    /// Stop the batch.
    Stop,
    /// Put the failed rows into new chunks.
    Retry,
    /// Save the failed rows as a file.
    SaveFailed,
    /// Start a batch that waits (the host asks in the operating system's window).
    Start,
    /// Which of the three choices after an interrupted run.
    Pick(ResolvePick),
    /// The label number typed.
    FromLabel(String),
    /// Carry out the choice (the host asks in the operating system's window).
    Resolve,
    /// Another filter.
    Filter(RunFilter),
    /// The next page of results.
    NextPage,
    /// The previous page of results.
    PrevPage,
    /// The row number typed in "Jump to row".
    Jump(String),
    /// Go to the row typed.
    JumpGo,
    /// Read the status now.
    Refresh,
    /// Ask the engine again (the background service held the data folder).
    CheckAgain,
    /// Open the batch the same plan already started.
    OpenStarted(BatchRef),
}

/// The id of the root of the step.
pub(crate) const ROOT_ID: &str = "rn-root";
/// The id of the results list.
pub(crate) const LIST_ID: &str = "rn-list";
/// The id of the filter tabs.
pub(crate) const FILTERS_ID: &str = "rn-filters";

fn state_class(state: RunRowState) -> &'static str {
    match state {
        RunRowState::Sent => "rn-row sent",
        RunRowState::Failed => "rn-row failed",
        RunRowState::Unknown => "rn-row unknown",
        RunRowState::NotSent => "rn-row not-sent",
        RunRowState::Waiting | RunRowState::Sending => "rn-row waiting",
    }
}

/// One result row.
#[component]
fn ResultRow(row: RunRow, active: bool) -> Element {
    let n = row.row_no;
    let number = group_thousands(n);
    let class = if active {
        format!("{} active", state_class(row.state))
    } else {
        state_class(row.state).to_owned()
    };
    rsx! {
        div {
            id: "rn-row-{n}",
            class: "{class}",
            role: "option",
            "aria-selected": "false",
            span { class: "rn-row-no", "{number}" }
            span { class: "rn-row-state", "{row.state.label()}" }
            span { class: "rn-row-why",
                if let Some(reason) = row.reason {
                    "{reason}"
                }
                if let Some(code) = &row.code {
                    details {
                        summary { "Details" }
                        p { class: "batch-muted", "{code}" }
                    }
                }
            }
        }
    }
}

/// The filter tabs: Left and Right move between them and choose.
#[component]
fn Filters(current: RunFilter, chip: String, on_event: EventHandler<RunEvent>) -> Element {
    let at = RunFilter::ALL
        .iter()
        .position(|f| *f == current)
        .unwrap_or(0);
    rsx! {
        div {
            id: "{FILTERS_ID}",
            class: "rn-filters",
            role: "tablist",
            "aria-label": "Which results to list",
            onkeydown: move |e| {
                let to = match e.key() {
                    Key::ArrowRight => Some((at + 1).min(RunFilter::ALL.len() - 1)),
                    Key::ArrowLeft => Some(at.saturating_sub(1)),
                    Key::Home => Some(0),
                    Key::End => Some(RunFilter::ALL.len() - 1),
                    _ => None,
                };
                if let Some(to) = to {
                    e.prevent_default();
                    on_event.call(RunEvent::Filter(RunFilter::ALL[to]));
                }
            },
            for (i, f) in RunFilter::ALL.iter().copied().enumerate() {
                button {
                    key: "{i}",
                    id: "rn-filter-{i}",
                    class: if f == current { "rn-filter selected" } else { "rn-filter" },
                    r#type: "button",
                    role: "tab",
                    "aria-selected": "{f == current}",
                    tabindex: if f == current { "0" } else { "-1" },
                    onclick: move |_| on_event.call(RunEvent::Filter(f)),
                    if f == RunFilter::Failures {
                        "{chip}"
                    } else {
                        "{f.label()}"
                    }
                }
            }
        }
    }
}

/// The results: a page of rows, Previous and Next, and "Jump to row".
#[component]
fn Results(screen: RunScreen, status: RunStatus, on_event: EventHandler<RunEvent>) -> Element {
    let count = screen.rows.len();
    let mut active = use_signal(|| 0usize);
    let current = active().min(count.saturating_sub(1));
    let active_no = screen.rows.get(current).map(|r| r.row_no);
    let first = screen.rows.first().map(|r| r.row_no);
    let last = screen.rows.last().map(|r| r.row_no);
    let chip = failures_chip(&status);
    let has_prev = screen.page_starts.len() > 1;
    rsx! {
        section { class: "rn-results", "aria-label": "Results",
            h3 { class: "batch-panel-title", "Results" }
            Filters { current: screen.filter, chip, on_event }
            div {
                id: "{LIST_ID}",
                class: "rn-list",
                role: "listbox",
                tabindex: "0",
                "aria-label": "Results by row",
                "aria-activedescendant": if let Some(n) = active_no { "rn-row-{n}" } else { "" },
                onkeydown: move |e| {
                    match e.key() {
                        Key::ArrowDown => {
                            e.prevent_default();
                            active.set((current + 1).min(count.saturating_sub(1)));
                        }
                        Key::ArrowUp => {
                            e.prevent_default();
                            active.set(current.saturating_sub(1));
                        }
                        Key::Home => {
                            e.prevent_default();
                            active.set(0);
                        }
                        Key::End => {
                            e.prevent_default();
                            active.set(count.saturating_sub(1));
                        }
                        _ => {}
                    }
                },
                for (i, row) in screen.rows.iter().cloned().enumerate() {
                    ResultRow { key: "{row.row_no}", row, active: current == i }
                }
            }
            if screen.rows.is_empty() && !screen.loading_rows && screen.more {
                p { class: "batch-muted", id: "rn-searching", "Looking for the next failed rows. Press Next to go on." }
            } else if screen.rows.is_empty() && !screen.loading_rows {
                p { class: "batch-muted", id: "rn-none", "No rows here." }
            }
            div { class: "rn-pager",
                button {
                    class: "btn",
                    id: "rn-prev",
                    r#type: "button",
                    disabled: !has_prev || screen.loading_rows,
                    onclick: move |_| on_event.call(RunEvent::PrevPage),
                    "\u{2039} Previous"
                }
                if let (Some(a), Some(b)) = (first, last) {
                    span { class: "batch-muted", id: "rn-showing",
                        "Rows {group_thousands(a)} to {group_thousands(b)}"
                        if let Some(total) = screen.total {
                            " of {group_thousands(total)}"
                        }
                        " ({group_thousands(count as u64)} on this page)."
                    }
                }
                button {
                    class: "btn",
                    id: "rn-next",
                    r#type: "button",
                    disabled: !screen.more || screen.loading_rows,
                    onclick: move |_| on_event.call(RunEvent::NextPage),
                    "Next \u{203a}"
                }
                label { class: "pv-field", r#for: "rn-jump",
                    span { "Jump to row" }
                    input {
                        id: "rn-jump",
                        r#type: "text",
                        inputmode: "numeric",
                        value: "{screen.jump}",
                        oninput: move |e| on_event.call(RunEvent::Jump(e.value())),
                        onkeydown: move |e| {
                            if e.key() == Key::Enter {
                                e.prevent_default();
                                on_event.call(RunEvent::JumpGo);
                            }
                        },
                    }
                }
                button { class: "btn", id: "rn-jump-go", r#type: "button", onclick: move |_| on_event.call(RunEvent::JumpGo), "Go" }
            }
        }
    }
}

/// The facts of the batch, as the mockup's "This batch" card.
#[component]
fn BatchCard(
    file_name: Option<DisplayText>,
    printer: Option<DisplayText>,
    labels: Option<u64>,
    media: Option<DisplayText>,
) -> Element {
    rsx! {
        dl { class: "rn-card", "aria-label": "This batch",
            if let Some(name) = file_name {
                div { dt { "File" } dd { "{name}" } }
            }
            if let Some(printer) = printer {
                div { dt { "Printer" } dd { "{printer}" } }
            }
            if let Some(media) = media {
                div { dt { "Label size" } dd { "{media}" } }
            }
            if let Some(labels) = labels {
                div { dt { "Labels" } dd { "{group_thousands(labels)}" } }
            }
        }
    }
}

/// The box that a big batch needs, and Print.
#[component]
fn PrintControls(
    screen: RunScreen,
    prints: Option<u64>,
    on_event: EventHandler<RunEvent>,
) -> Element {
    let big = prints.is_some_and(needs_large_confirmation);
    rsx! {
        if big {
            div { class: "batch-banner warning", role: "status", id: "rn-large",
                p { class: "batch-banner-text",
                    "That is more than {group_thousands(CONFIRM_LARGE_PRINTS)} labels, counting every copy."
                }
                p { class: "batch-muted", "Please check the printer and the paper first." }
                label { class: "rn-check", r#for: "rn-large-ack",
                    input {
                        id: "rn-large-ack",
                        r#type: "checkbox",
                        checked: screen.large_ack,
                        onchange: move |e| on_event.call(RunEvent::LargeAck(e.checked())),
                    }
                    span {
                        "I checked the printers and paper and I want to print "
                        if let Some(n) = prints { "{group_thousands(n)}" }
                        " labels."
                    }
                }
            }
        }
        p { class: "batch-muted", "Reyin asks you to confirm in a separate window before anything is printed." }
        button {
            class: "btn primary",
            id: "rn-print",
            r#type: "button",
            disabled: !screen.can_print(),
            onclick: move |_| on_event.call(RunEvent::Print),
            "Print"
        }
    }
}

/// What the second check, made just before the start, found when it stops the start (a finding
/// that blocks the batch) or the person is to see it.
#[component]
fn CheckedBody(
    checked: CheckedView,
    screen: RunScreen,
    on_event: EventHandler<RunEvent>,
) -> Element {
    let line = checked.line();
    let blocked = !checked.blocking.is_empty();
    rsx! {
        div { class: "batch-banner warning", role: "status", id: "rn-checked",
            h3 { class: "batch-panel-title", "Reyin checked every row again before starting" }
            p { class: "batch-banner-text", "{line}." }
            p { class: "batch-muted", "Nothing has been printed. Look at what was found, then press Print to start." }
            for (i, notice) in checked.notices.iter().enumerate() {
                p { key: "{i}", class: "batch-muted", "{notice.sentence()}" }
            }
            if blocked {
                p { class: "batch-banner-text", "{Gate::RawElement.sentence().map_or(String::new(), |s| s.as_str().to_owned())}" }
            }
        }
        PrintControls { screen: screen.clone(), prints: Some(checked.labels), on_event }
    }
}

fn paused_controls(
    status: &RunStatus,
    state: RunState,
    screen: &RunScreen,
    on_event: EventHandler<RunEvent>,
) -> Element {
    let local = !status.batch.is_daemon();
    let busy = screen.busy;
    let retry = status.counts.failed > 0 && local;
    // Nothing is sent after a label that waited more than 24 hours, so Continue would do nothing.
    let resume = local && status.pause != Some(PauseKind::Expired);
    rsx! {
        div { class: "batch-actions",
            if resume {
                button { class: "btn primary", id: "rn-resume", r#type: "button", disabled: busy, onclick: move |_| on_event.call(RunEvent::Resume), "Continue printing" }
            }
            if retry {
                button { class: "btn", id: "rn-retry", r#type: "button", disabled: busy, onclick: move |_| on_event.call(RunEvent::Retry), "Retry failed rows" }
            }
            if status.counts.failed + status.counts.interrupted > 0 {
                button { class: "btn", id: "rn-save", r#type: "button", disabled: busy, onclick: move |_| on_event.call(RunEvent::SaveFailed), "Save failed rows" }
            }
            button { class: "btn", id: "rn-stop", r#type: "button", disabled: busy, onclick: move |_| on_event.call(RunEvent::Stop), "Stop" }
        }
        if state == RunState::PrinterOffline {
            p { class: "batch-muted", "The same help as on the Print tab: check the power and the cable." }
        }
    }
}

/// The choice after an interrupted run. Nothing is chosen for the person.
fn interrupted_controls(
    status: &RunStatus,
    screen: &RunScreen,
    on_event: EventHandler<RunEvent>,
) -> Element {
    let picks = [
        ResolvePick::First,
        ResolvePick::FromLabel,
        ResolvePick::Skip,
    ];
    let doubtful = status.doubtful;
    let busy = screen.busy;
    let pick = screen.pick;
    rsx! {
        fieldset { class: "rn-resolve", id: "rn-resolve",
            legend { "What should Reyin do?" }
            for (i, option) in RESOLVE_OPTIONS.iter().enumerate() {
                div { key: "{i}", class: "rn-choice",
                    label { r#for: "rn-pick-{i}",
                        input {
                            id: "rn-pick-{i}",
                            r#type: "radio",
                            name: "rn-pick",
                            checked: pick == picks[i],
                            onchange: move |_| on_event.call(RunEvent::Pick(picks[i])),
                        }
                        span { "{option.label}" }
                    }
                    if i == 1 {
                        input {
                            id: "rn-from-label",
                            r#type: "text",
                            inputmode: "numeric",
                            "aria-label": "Label number",
                            value: "{screen.from_label}",
                            oninput: move |e| on_event.call(RunEvent::FromLabel(e.value())),
                        }
                    }
                    p { class: "batch-muted", "{option.help}" }
                }
            }
            if let Some((a, b)) = doubtful {
                p { class: "batch-muted", "The doubtful labels are {a} to {b}." }
            }
        }
        div { class: "batch-actions",
            button {
                class: "btn primary",
                id: "rn-resolve-go",
                r#type: "button",
                disabled: busy || pick == ResolvePick::Nothing,
                onclick: move |_| on_event.call(RunEvent::Resolve),
                "Continue"
            }
            button { class: "btn", id: "rn-stop", r#type: "button", disabled: busy, onclick: move |_| on_event.call(RunEvent::Stop), "Stop the batch" }
        }
    }
}

/// The buttons a status offers.
fn controls(
    status: &RunStatus,
    state: RunState,
    screen: &RunScreen,
    on_event: EventHandler<RunEvent>,
) -> Element {
    let busy = screen.busy;
    let local = !status.batch.is_daemon();
    match state {
        RunState::Printing | RunState::BigRunning | RunState::OddNames => rsx! {
            div { class: "batch-actions",
                if local {
                    button { class: "btn", id: "rn-pause", r#type: "button", disabled: busy, onclick: move |_| on_event.call(RunEvent::Pause), "Pause" }
                }
                button { class: "btn", id: "rn-stop", r#type: "button", disabled: busy, onclick: move |_| on_event.call(RunEvent::Stop), "Stop" }
            }
        },
        RunState::Paused | RunState::SomeFailed | RunState::PrinterOffline => {
            paused_controls(status, state, screen, on_event)
        }
        RunState::Interrupted => interrupted_controls(status, screen, on_event),
        RunState::AwaitingStart => rsx! {
            div { class: "batch-actions",
                button { class: "btn primary", id: "rn-start", r#type: "button", disabled: busy, onclick: move |_| on_event.call(RunEvent::Start), "Start" }
                button { class: "btn", id: "rn-stop", r#type: "button", disabled: busy, onclick: move |_| on_event.call(RunEvent::Stop), "Do not print it" }
            }
            p { class: "batch-muted", "Reyin asks you to confirm in a separate window before anything is printed." }
        },
        RunState::SecretRestart => rsx! {
            div { class: "batch-actions",
                button { class: "btn primary", id: "rn-again", r#type: "button", onclick: move |_| on_event.call(RunEvent::Close), "Start over from the file" }
            }
        },
        RunState::DoneWithFailed => rsx! {
            div { class: "batch-actions",
                if local && status.counts.failed > 0 {
                    button { class: "btn primary", id: "rn-retry", r#type: "button", disabled: busy, onclick: move |_| on_event.call(RunEvent::Retry), "Print the failed rows again" }
                }
                button { class: "btn", id: "rn-save", r#type: "button", disabled: busy, onclick: move |_| on_event.call(RunEvent::SaveFailed), "Save failed rows as a file" }
            }
        },
        _ => rsx! {},
    }
}

/// The screen of a batch.
#[component]
fn StatusBody(
    status: RunStatus,
    state: RunState,
    screen: RunScreen,
    on_event: EventHandler<RunEvent>,
) -> Element {
    let head = headline(&status, state);
    let counts = counts_line(&status);
    let why = explanation(&status, state);
    let speed = screen.rate.per_second();
    let left = if matches!(
        state,
        RunState::Printing | RunState::BigRunning | RunState::OddNames
    ) {
        screen.rate.time_left(status.counts.waiting())
    } else {
        None
    };
    let unknown_pause = match &status.pause {
        Some(PauseKind::Unknown(text)) => Some(text.clone()),
        _ => None,
    };
    let secret_note = status.secret_present && status.phase != RunPhase::Done;
    let big = matches!(state, RunState::BigRunning);
    rsx! {
        div { class: if matches!(state, RunState::Printing | RunState::BigRunning | RunState::OddNames | RunState::Done | RunState::Stopping) { "batch-banner" } else { "batch-banner warning" }, role: "status", id: "rn-headline",
            h3 { class: "batch-panel-title", "{head}" }
            p { class: "batch-banner-text", id: "rn-counts", "{counts}" }
            if let Some(left) = left {
                p { class: "batch-muted", "{left}" }
            }
            if let Some(speed) = speed {
                if big {
                    p { class: "batch-muted", "About {speed.round()} labels a second." }
                }
            }
            if let Some(why) = why {
                p { class: "batch-muted", id: "rn-why", "{why}" }
            }
            if secret_note && state != RunState::SecretRestart {
                p { class: "batch-muted", "This batch has a secret value, so it cannot carry on by itself after a restart." }
            }
            if let Some(text) = unknown_pause {
                details {
                    summary { "Details" }
                    p { class: "batch-muted", "{text}" }
                }
            }
            if let Some(code) = &status.error_code {
                details {
                    summary { "Details" }
                    p { class: "batch-muted", "{code}" }
                }
            }
        }
        {controls(&status, state, &screen, on_event)}
        if big {
            p { class: "batch-muted", "Results are loaded one page at a time and this screen updates every few seconds." }
        }
        BatchCard { file_name: Some(status.title.clone()), printer: status.printer.clone(), labels: Some(status.labels), media: None }
        Results { screen: screen.clone(), status: status.clone(), on_event }
    }
}

/// Step 5.
#[component]
pub(crate) fn RunStepView(
    file_name: Option<DisplayText>,
    screen: RunScreen,
    on_event: EventHandler<RunEvent>,
) -> Element {
    let state = run_state(&screen);
    let has_batch = screen.status().is_some();
    let body = match &screen.load {
        RunLoad::Opening => rsx! {
            p { class: "batch-banner", role: "status", "Opening the batch\u{2026}" }
        },
        RunLoad::Starting => rsx! {
            div { class: "batch-banner", role: "status", id: "rn-starting",
                p { class: "batch-banner-text", "Waiting for you to confirm in the other window\u{2026}" }
                p { class: "batch-muted", "Nothing is printed until you do." }
            }
        },
        RunLoad::Locked => rsx! {
            div { class: "batch-banner warning", role: "alert", id: "rn-locked",
                p { class: "batch-banner-text", "Reyin's background service is using the data folder, so this batch cannot be opened from here right now." }
                p { class: "batch-muted", "Stop the background service, or wait until it is done, then check again." }
                button { class: "btn", id: "rn-check-again", r#type: "button", onclick: move |_| on_event.call(RunEvent::CheckAgain), "Check again" }
            }
        },
        RunLoad::Changed => rsx! {
            div { class: "batch-banner danger", role: "alert", id: "rn-changed",
                p { class: "batch-banner-text", "The file or the settings changed since the preview." }
                p { class: "batch-muted", "Nothing was printed. Go back, check the labels again, then print." }
            }
        },
        RunLoad::CouldNotStart(error) => {
            let sentence = start_failure_sentence(error);
            rsx! {
                div { class: "batch-banner danger", role: "alert", id: "rn-could-not",
                    h3 { class: "batch-panel-title", "We could not start printing" }
                    p { class: "batch-banner-text", "{sentence}" }
                    if let Some(code) = error.code {
                        details {
                            summary { "Details" }
                            p { class: "batch-muted", "{code}" }
                        }
                    }
                }
            }
        }
        RunLoad::AlreadyStarted(batch) => {
            let batch = *batch;
            rsx! {
                div { class: "batch-banner danger", role: "alert", id: "rn-could-not",
                    h3 { class: "batch-panel-title", "We could not start printing" }
                    p { class: "batch-banner-text", "This batch was already started." }
                    p { class: "batch-muted", "A batch with the same file and settings is running or finished. Starting it again would print every label twice." }
                    button { class: "btn primary", id: "rn-open-started", r#type: "button", onclick: move |_| on_event.call(RunEvent::OpenStarted(batch)), "Open the running batch" }
                }
            }
        }
        RunLoad::Failed(error) => rsx! {
            div { class: "batch-banner danger", role: "alert", id: "rn-failed",
                p { class: "batch-banner-text", "{error.message}" }
                button { class: "btn", id: "rn-refresh", r#type: "button", onclick: move |_| on_event.call(RunEvent::Refresh), "Try again" }
            }
        },
        RunLoad::Ready(summary) => {
            let summary: PlanSummary = (**summary).clone();
            let prints = summary.labels;
            let gate_sentence = Gate::of(&summary).sentence();
            rsx! {
                BatchCard {
                    file_name: file_name.clone(),
                    printer: Some(summary.printer.clone()),
                    labels: summary.labels,
                    media: summary.media.clone(),
                }
                p { class: "batch-banner-text", id: "rn-ready",
                    if let Some(n) = prints {
                        "{group_thousands(n)} labels are ready to print."
                    } else {
                        "{group_thousands(summary.ready)} rows are ready. The labels are counted when you press Print."
                    }
                }
                if let Some(sentence) = gate_sentence {
                    p { class: "batch-banner warning", role: "status", id: "rn-gate", "{sentence}" }
                }
                if summary.secret_present {
                    p { class: "batch-muted", "This batch has a secret value, so it cannot carry on by itself after a restart." }
                }
                PrintControls { screen: screen.clone(), prints, on_event }
            }
        }
        RunLoad::Checked(checked) => rsx! {
            CheckedBody { checked: (**checked).clone(), screen: screen.clone(), on_event }
        },
        RunLoad::Status(status) => rsx! {
            StatusBody { status: (**status).clone(), state, screen: screen.clone(), on_event }
        },
    };
    rsx! {
        section {
            id: "{ROOT_ID}",
            class: "batch-step rn-step",
            "aria-label": "Print the labels",
            "data-state": "{state.slug()}",
            "data-mockup-state": "{state.number()}",
            tabindex: "-1",
            div { class: "batch-heading",
                FocusHeading { title: "Print the labels" }
                span { class: "batch-step-note", "Step 5 of 5." }
            }
            if let Some(notice) = screen.notice {
                p { class: "batch-banner warning", role: "status", id: "rn-notice", "{notice}" }
            }
            {body}
            div { class: "batch-foot",
                if has_batch {
                    span { class: "batch-muted", "Closing does not stop a batch that is printing." }
                    button { class: "btn primary", id: "rn-close", r#type: "button", onclick: move |_| on_event.call(RunEvent::Close), "Finish" }
                } else {
                    button { class: "btn", id: "rn-back", r#type: "button", disabled: screen.busy || matches!(screen.load, RunLoad::Starting), onclick: move |_| on_event.call(RunEvent::Back), "Back" }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
