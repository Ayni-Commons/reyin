//! The Run history screen (mockup P-28, UI plan 3.5 and 3.6): a flow chooser, the runs of
//! the chosen flow, one run in detail (steps, tries, batches, what a waiting run waits for) and a
//! dry run. **Read only, but for one call**: the dry run starts a run that prints and sends nothing
//! (`flow.run` with `mode: dry`, listed in `UNCONFIRMED_MUTATIONS`). The mockup also draws a live
//! run, run again, answering a waiting run, the message excerpt switch, the "would print" detail of a
//! dry run, a duplicate row and a daily-limit state; none is built (no call carries them yet).
//!
//! Two layers, as every screen of this workspace:
//!
//! * [`HistoryView`] draws what it is given and reports what the person did as a
//!   [`HistoryAction`]. It holds no API, so a test gives it hostile text in any field.
//! * [`HistoryPanel`] owns the state ([`HistoryModel`]), reads through the installed host's
//!   [`AutomationApi`] (`flow.list`, `flow.history`, `flow.run_status`) and turns each action into
//!   reads. An open run is read again while it works; the run list is read again now and then.
//!
//! Every text from the service is a `DisplayText` shown as a text node: the flow's name, a step id,
//! a batch id, the step a waiting run is held at, an excerpt. A failure shows the fixed sentence of
//! its kind. No `eval`; the one field that takes text from the person is the sample of a dry run, and
//! the model drops it the moment Run is pressed.
//!
//! **Stale answers.** The model counts the reads that replace what is shown (a flow chosen, a run
//! opened, a dry run started); an answer asked for under an older count, or for another flow or run
//! than the one shown now, is dropped.

mod detail;
mod dry;
mod runs;

use crate::host;
use dioxus::prelude::*;
use reyin_editor_core::screens::automation::history::RUN_PAGE_ROWS;
use reyin_editor_core::screens::automation::history::{RunFilter, RunWatch};
use reyin_editor_core::screens::automation::history_model::{
    DryModel, DryPhase, FlowChoice, HistoryAction, HistoryModel, HistoryState, OpenRun,
    REFRESH_RUNS, RunsModel, row_step,
};
use reyin_editor_core::screens::automation::hub::FLOW_PAGE_ROWS;
use reyin_editor_core::screens::{AutomationApi, PageRequest};
use std::rc::Rc;
use std::time::Duration;

pub(crate) use detail::DetailPane;
pub(crate) use dry::DryPanel;
pub(crate) use runs::RunsPane;

#[cfg(test)]
mod tests;

/// How long the refresh loop sleeps when there is nothing to read, before it looks at the state
/// again. It calls nothing.
const WAKE: Duration = Duration::from_secs(5);

/// The chosen flow, as the screen draws it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ChosenView {
    /// The flow.
    pub(crate) flow: FlowChoice,
    /// Its runs.
    pub(crate) runs: Option<RunsModel>,
    /// The run open in detail.
    pub(crate) open: Option<OpenRun>,
    /// The dry run panel.
    pub(crate) dry: DryModel,
}

/// The run history screen, drawn from what it is given.
#[component]
pub(crate) fn HistoryView(
    state: HistoryState,
    flows: Vec<FlowChoice>,
    more_flows: bool,
    chosen: Option<ChosenView>,
    on_event: EventHandler<HistoryAction>,
) -> Element {
    let mut handles = use_signal(Vec::<Option<Rc<MountedData>>>::new);
    let count = flows.len();
    let reason = state.reason();
    let action = state.action();
    let chosen_index = chosen
        .as_ref()
        .and_then(|c| flows.iter().position(|f| f.id == c.flow.id));
    let show_list = count > 0 && state != HistoryState::Offline;
    rsx! {
        section { class: "hist-screen", "aria-label": "Run history",
            div { class: "hub-bar",
                h2 { class: "hub-title", "Run history" }
                if matches!(state, HistoryState::Empty | HistoryState::List) {
                    if let Some(action) = action {
                        button {
                            id: "hist-check",
                            class: "text-button",
                            r#type: "button",
                            onclick: move |_| on_event.call(HistoryAction::Reload),
                            "{action.label}"
                        }
                    }
                }
            }
            p { class: "screen-note hist-readonly",
                "This screen shows what the background service reports. The only thing it can start is a dry run, which prints and sends nothing."
            }
            match state {
                HistoryState::Loading => rsx! {
                    p { class: "screen-note", role: "status", "{reason}" }
                },
                HistoryState::Empty => rsx! {
                    p { class: "hub-empty", "{reason}" }
                },
                HistoryState::ErrorReading(_) | HistoryState::Offline => rsx! {
                    div { class: "hub-error", role: "alert",
                        p { "{reason}" }
                        if let Some(action) = action {
                            button {
                                class: "primary",
                                r#type: "button",
                                onclick: move |_| on_event.call(HistoryAction::Reload),
                                "{action.label}"
                            }
                        }
                    }
                },
                HistoryState::List => rsx! {},
            }
            if show_list {
                div { id: "hist-two", class: "hist-two",
                    div { class: "hist-flows",
                        ul { class: "hist-items", "aria-label": "Flows",
                            for (index , flow) in flows.iter().enumerate() {
                                FlowItem {
                                    key: "{index}",
                                    flow: flow.clone(),
                                    index,
                                    chosen: chosen_index == Some(index),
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
                        if more_flows && state == HistoryState::List {
                            button {
                                class: "text-button",
                                r#type: "button",
                                onclick: move |_| on_event.call(HistoryAction::MoreFlows),
                                "Show more flows"
                            }
                        }
                    }
                    if let Some(chosen) = chosen {
                        ChosenPane { chosen, on_event }
                    } else {
                        p { class: "screen-note hist-pick", "Choose a flow to see its runs." }
                    }
                }
            }
        }
    }
}

/// One flow of the chooser: a plain button that chooses it.
#[component]
fn FlowItem(
    flow: FlowChoice,
    index: usize,
    chosen: bool,
    on_event: EventHandler<HistoryAction>,
    on_mounted: EventHandler<(usize, Rc<MountedData>)>,
    on_arrow: EventHandler<(usize, String)>,
) -> Element {
    let position = index + 1;
    let label = format!("Show the runs of {} (flow {position})", flow.name);
    let (click_id, key_id) = (flow.id.clone(), flow.id.clone());
    let button_id = format!("hist-flow-{index}");
    let item_class = if chosen {
        "hist-item is-open"
    } else {
        "hist-item"
    };
    let current = if chosen { "true" } else { "false" };
    rsx! {
        li { class: "{item_class}",
            button {
                id: "{button_id}",
                class: "conn-row",
                r#type: "button",
                "aria-label": "{label}",
                "aria-current": "{current}",
                onmounted: move |e| on_mounted.call((index, e.data())),
                onclick: move |_| on_event.call(HistoryAction::Choose(click_id.clone())),
                onkeydown: move |e| {
                    if e.key() == Key::Enter || e.key() == Key::Character(" ".to_owned()) {
                        e.prevent_default();
                        on_event.call(HistoryAction::Choose(key_id.clone()));
                        return;
                    }
                    let key = e.key().to_string();
                    if matches!(key.as_str(), "ArrowDown" | "ArrowUp" | "Home" | "End") {
                        e.prevent_default();
                        on_arrow.call((index, key));
                    }
                },
                span { class: "screen-text conn-name", "{flow.name}" }
            }
            if flow.enabled {
                span { class: "chip chip-on", "On" }
            } else {
                span { class: "chip chip-off", "Off" }
            }
        }
    }
}

/// The right-hand side: the open run, or the dry run panel and the run table of the flow.
#[component]
fn ChosenPane(chosen: ChosenView, on_event: EventHandler<HistoryAction>) -> Element {
    let ChosenView {
        flow,
        runs,
        open,
        dry,
    } = chosen;
    if let Some(run) = open {
        return rsx! {
            div { class: "hist-pane",
                // Escape goes back to the table.
                div {
                    onkeydown: move |e| {
                        if e.key() == Key::Escape {
                            e.prevent_default();
                            on_event.call(HistoryAction::CloseRun);
                        }
                    },
                    DetailPane { flow_name: flow.name.clone(), run, on_event }
                }
            }
        };
    }
    let dry_open = dry.phase() != DryPhase::Closed;
    rsx! {
        div { class: "hist-pane",
            div { class: "hub-bar",
                h3 { class: "conn-detail-title screen-text", "{flow.name}" }
                if !dry_open {
                    button {
                        id: "hist-dry-open",
                        class: "text-button",
                        r#type: "button",
                        onclick: move |_| on_event.call(HistoryAction::OpenDry),
                        "Dry run\u{2026}"
                    }
                }
            }
            DryPanel { dry, on_event }
            if let Some(runs) = runs {
                RunsPane { runs, on_event }
            }
        }
    }
}

// ---- the state-holding layer ------------------------------------------------------------------

/// The signals the screen's state lives in. `Copy`, so a spawned call can hold them.
#[derive(Clone, Copy)]
pub(crate) struct Sig {
    model: Signal<HistoryModel>,
    /// A read from the start is in flight: another is ignored (a double click reads once).
    reading: Signal<bool>,
}

impl Sig {
    /// New state; call it from a component (it makes signals).
    pub(crate) fn new() -> Self {
        Self {
            model: use_signal(HistoryModel::new),
            reading: use_signal(|| false),
        }
    }
}

/// Read the first page of `flow`'s runs, under the current count.
async fn read_runs_first(
    api: &Rc<dyn AutomationApi>,
    mut sig: Sig,
    flow: &reyin_editor_core::screens::automation::hub::FlowId,
) {
    let generation = sig.model.peek().runs_generation();
    let result = api
        .flow_history(
            flow,
            RunFilter::default(),
            PageRequest::control(RUN_PAGE_ROWS),
            None,
        )
        .await;
    sig.model.write().apply_runs_first(flow, generation, result);
}

/// The first read: the flows, then the runs of the flow that is chosen (or the only one there is).
pub(crate) async fn read_all(api: Rc<dyn AutomationApi>, mut sig: Sig) {
    sig.reading.set(true);
    sig.model.write().begin_read(true);
    let generation = sig.model.peek().list_generation();
    match api
        .list_flows(PageRequest::control(FLOW_PAGE_ROWS), None)
        .await
    {
        Ok(page) => sig.model.write().apply_flows(generation, &page),
        Err(error) => sig.model.write().fail(generation, &error),
    }
    sig.model.write().close_if_gone();
    let auto = sig.model.write().auto_choose();
    let flow = auto.or_else(|| sig.model.peek().selected().cloned());
    if let Some(flow) = flow {
        read_runs_first(&api, sig, &flow).await;
    }
    sig.reading.set(false);
}

/// One periodic read of the first page of the chosen flow's runs.
pub(crate) async fn refresh(api: &Rc<dyn AutomationApi>, mut sig: Sig) {
    if *sig.reading.peek() {
        return;
    }
    let (flow, generation) = {
        let model = sig.model.peek();
        (model.selected().cloned(), model.runs_generation())
    };
    let Some(flow) = flow else {
        return;
    };
    let result = api
        .flow_history(
            &flow,
            RunFilter::default(),
            PageRequest::control(RUN_PAGE_ROWS),
            None,
        )
        .await;
    sig.model
        .write()
        .apply_runs_refresh(&flow, generation, result);
}

/// Read the runs again every [`REFRESH_RUNS`] while a flow is chosen. Ends with the component.
async fn refresh_loop(api: Rc<dyn AutomationApi>, sig: Sig) {
    loop {
        let due = {
            let model = sig.model.peek();
            model.state() == HistoryState::List && model.selected().is_some()
        };
        tokio::time::sleep(if due { REFRESH_RUNS } else { WAKE }).await;
        let due = {
            let model = sig.model.peek();
            model.state() == HistoryState::List && model.selected().is_some()
        };
        if due {
            refresh(&api, sig).await;
        }
    }
}

/// Read a run again: by change counter when `since` is given (`Unchanged` answers briefly), whole
/// when it is not. A run that works is read whole, because the service's counter moves when the run
/// changes state and not when a step finishes, so a read "since" it would hide step progress.
async fn read_again(
    api: &Rc<dyn AutomationApi>,
    run: &reyin_editor_core::screens::automation::history::RunId,
    since: Option<u64>,
) -> Result<RunWatch, reyin_editor_core::screens::ApiError> {
    match since {
        Some(seq) => api.watch_run(run, seq).await,
        None => api.run_detail(run).await.map(RunWatch::Changed),
    }
}

/// Read the open run until it is over, closed, or another run is open: the first read, then a watch
/// by change counter at the pace of its state.
async fn watch_open(
    api: &Rc<dyn AutomationApi>,
    mut sig: Sig,
    run: &reyin_editor_core::screens::automation::history::RunId,
) {
    let generation = sig.model.peek().open_generation();
    let first = api.run_detail(run).await;
    sig.model.write().apply_detail(run, generation, first);
    loop {
        let (wait, since) = {
            let model = sig.model.peek();
            if model.open_generation() != generation {
                return;
            }
            let Some(open) = model.open() else {
                return;
            };
            (open.next_watch(), open.watch_since())
        };
        let Some(wait) = wait else {
            return;
        };
        tokio::time::sleep(wait).await;
        if sig.model.peek().open_generation() != generation {
            return;
        }
        let result = read_again(api, run, since).await;
        sig.model.write().apply_watch(run, generation, result);
    }
}

/// Read a started dry run until it ends, the panel is closed, or it has been asked for long enough.
async fn watch_dry(api: &Rc<dyn AutomationApi>, mut sig: Sig, generation: u64) {
    loop {
        let (watch, wait) = {
            let model = sig.model.peek();
            if model.dry_generation() != generation {
                return;
            }
            (model.dry_watch(), model.dry().next_watch())
        };
        let (Some((run, since)), Some(wait)) = (watch, wait) else {
            return;
        };
        tokio::time::sleep(wait).await;
        if sig.model.peek().dry_generation() != generation {
            return;
        }
        let result = read_again(api, &run, since).await;
        sig.model.write().apply_dry_watch(generation, &run, result);
    }
}

/// One thing the person did, as reads and, for Run, one dry run.
pub(crate) async fn handle(api: Rc<dyn AutomationApi>, mut sig: Sig, what: HistoryAction) {
    match what {
        HistoryAction::Reload | HistoryAction::MoreFlows if *sig.reading.peek() => {}
        HistoryAction::Reload => read_all(api, sig).await,
        HistoryAction::MoreFlows => {
            let after = sig.model.peek().next_flows().cloned();
            if let Some(after) = after {
                sig.reading.set(true);
                let generation = sig.model.peek().list_generation();
                match api
                    .list_flows(PageRequest::control(FLOW_PAGE_ROWS), Some(after))
                    .await
                {
                    Ok(page) => sig.model.write().apply_flows(generation, &page),
                    Err(error) => sig.model.write().fail(generation, &error),
                }
                sig.reading.set(false);
            }
        }
        HistoryAction::Choose(id) => {
            // Chosen already (Enter on its row and the click it also makes): nothing to read.
            if sig.model.peek().is_chosen(&id) || !sig.model.write().choose(&id) {
                return;
            }
            read_runs_first(&api, sig, &id).await;
        }
        HistoryAction::MoreRuns => {
            let (flow, after, generation) = {
                let model = sig.model.peek();
                let after = model.runs().and_then(|r| r.next().cloned());
                (model.selected().cloned(), after, model.runs_generation())
            };
            if let (Some(flow), Some(after)) = (flow, after) {
                let result = api
                    .flow_history(
                        &flow,
                        RunFilter::default(),
                        PageRequest::control(RUN_PAGE_ROWS),
                        Some(after.clone()),
                    )
                    .await;
                sig.model
                    .write()
                    .apply_runs_more(&flow, generation, &after, result);
            }
        }
        HistoryAction::ReloadRuns => {
            let Some(flow) = sig.model.peek().selected().cloned() else {
                return;
            };
            sig.model.write().restart_runs();
            read_runs_first(&api, sig, &flow).await;
        }
        HistoryAction::OpenRun(id) => {
            // Already open and read (Enter on its row and the click it also makes): nothing to read.
            let settled = {
                let model = sig.model.peek();
                model.is_open(&id) && model.open().is_some_and(|o| o.error.is_none())
            };
            if settled || !sig.model.write().open_run(&id) {
                return;
            }
            watch_open(&api, sig, &id).await;
        }
        HistoryAction::CloseRun => sig.model.write().close_run(),
        HistoryAction::OpenDry => {
            sig.model.write().open_dry();
        }
        HistoryAction::CloseDry => sig.model.write().close_dry(),
        HistoryAction::EditSample(text) => sig.model.write().edit_sample(&text),
        HistoryAction::EditAgain => sig.model.write().edit_again(),
        HistoryAction::RunDry => {
            // The sample leaves the model here: `submit_dry` clears it before anything is sent.
            let request = sig.model.write().submit_dry();
            let Some(request) = request else {
                return;
            };
            let result = api.dry_run(&request.flow, request.payload).await;
            sig.model
                .write()
                .apply_dry_start(request.generation, result);
            watch_dry(&api, sig, request.generation).await;
        }
    }
}

/// The screen drawn from the state in `sig`.
pub(crate) fn history_element(sig: Sig, on_event: EventHandler<HistoryAction>) -> Element {
    let model = sig.model.read();
    let chosen = model.chosen().map(|flow| ChosenView {
        flow: flow.clone(),
        runs: model.runs().cloned(),
        open: model.open().cloned(),
        dry: model.dry().clone(),
    });
    rsx! {
        HistoryView {
            state: model.state(),
            flows: model.flows().to_vec(),
            more_flows: model.next_flows().is_some(),
            chosen,
            on_event,
        }
    }
}

/// The screen of the installed host: reads when it appears, reads the runs again now and then, and
/// turns each action into reads.
#[component]
pub(crate) fn HistoryPanel() -> Element {
    let api = use_hook(|| host::installed().map(|h| h.automation));
    let sig = Sig::new();
    use_hook({
        let api = api.clone();
        move || {
            if let Some(api) = api {
                spawn(read_all(api.clone(), sig));
                spawn(refresh_loop(api, sig));
            }
        }
    });
    let Some(api) = api else {
        return rsx! {};
    };
    history_element(
        sig,
        EventHandler::new(move |action| {
            spawn(handle(api.clone(), sig, action));
        }),
    )
}
