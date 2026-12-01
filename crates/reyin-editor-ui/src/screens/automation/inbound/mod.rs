//! The Inbound endpoints screen (mockup P-27, UI plan 3.4): for each connection, the
//! address a shop posts to, what the listener is doing, the counters, a paged delivery log, the
//! backup check and how a shop reaches this computer. **Read only.** It makes no mutating call:
//! the mockup draws Copy address, Make a new secret, Delete them now and Open date and time
//! settings, and none is built (no clipboard port, no secret writing in this version, `hooks.purge`
//! drops the orders that wait, and there is no call to open the system settings).
//!
//! Two layers, as every screen of this workspace:
//!
//! * [`InboundView`] draws what it is given and reports what the person did as an
//!   [`InboundAction`]. It holds no API, so a test gives it hostile text in any field.
//! * [`InboundPanel`] owns the state ([`InboundModel`]), reads through the installed host's
//!   [`AutomationApi`] (`hooks.status`, `connection.list`, `hooks.deliveries`: all reads), turns
//!   each action into reads and reads the status again now and then ([`next_refresh`]).
//!
//! Every text from the service is a `DisplayText` shown as a text node. **The address is text,
//! never a link**: no `href`, no `src`, no `style` carries data (scan
//! `no_data_bound_url_attributes_in_screens`). A failed call shows the fixed sentence of its kind.
//! No `eval`, no secret anywhere: the screen has no field that could hold one.
//!
//! **Stale answers.** The model counts the reads that replace what is shown (a connection opened,
//! the list read again from the start); an answer asked for under an older count, or for a
//! connection that is no longer the open one, is dropped.

mod endpoint;
mod guide;
mod log;

use crate::host;
use dioxus::prelude::*;
use reyin_editor_core::screens::automation::hub::{CONNECTION_PAGE_ROWS, ConnectionName};
use reyin_editor_core::screens::automation::inbound::LOG_PAGE_ROWS;
use reyin_editor_core::screens::automation::inbound_model::{
    EndpointView, InboundAction, InboundModel, InboundState, ListenerChip, LogModel, RowView,
    next_refresh, queue_line, read_note, row_step,
};
use reyin_editor_core::screens::{AutomationApi, Cursor, PageRequest};
use std::rc::Rc;
use std::time::Duration;

pub(crate) use endpoint::EndpointPane;
pub(crate) use guide::{GuidanceView, SetupStepsView};
pub(crate) use log::LogPane;

#[cfg(test)]
mod tests;

/// How long the refresh loop sleeps when there is nothing to read (loading, an error, the service
/// gone), before it looks at the state again. It calls nothing.
const WAKE: Duration = Duration::from_secs(5);

/// The open connection, as the screen draws it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct OpenView {
    /// What the page says about the connection.
    pub(crate) endpoint: EndpointView,
    /// Its delivery log.
    pub(crate) log: Option<LogModel>,
    /// When the status was read.
    pub(crate) read_note: Option<String>,
}

/// The inbound endpoints screen, drawn from what it is given.
#[component]
pub(crate) fn InboundView(
    state: InboundState,
    rows: Vec<RowView>,
    more: bool,
    open: Option<OpenView>,
    on_event: EventHandler<InboundAction>,
) -> Element {
    // The rows' handles, so the arrow keys move the keyboard and Escape can hand it back.
    let mut handles = use_signal(Vec::<Option<Rc<MountedData>>>::new);
    let count = rows.len();
    let reason = state.reason();
    let action = state.action();
    let open_index = open
        .as_ref()
        .and_then(|o| rows.iter().position(|r| r.id == o.endpoint.id));
    let is_open = open.is_some();
    let show_list = count > 0 && state != InboundState::Offline;
    let show_guide =
        matches!(state, InboundState::List | InboundState::ErrorReading(_)) && count > 0;
    let chip = open
        .as_ref()
        .map_or(ListenerChip::NotReported, |o| o.endpoint.chip);
    // Dynamic, so the wrapper has an id a test can find (a static one lives in the template).
    let two_id = "inb-two";
    rsx! {
        section { class: "inb-screen", "aria-label": "Inbound endpoints",
            div { class: "hub-bar",
                h2 { class: "hub-title", "Inbound endpoints" }
                if matches!(state, InboundState::Empty | InboundState::List) {
                    if let Some(action) = action {
                        button {
                            id: "inb-check",
                            class: "text-button",
                            r#type: "button",
                            onclick: move |_| on_event.call(InboundAction::Reload),
                            "{action.label}"
                        }
                    }
                }
            }
            p { class: "screen-note inb-readonly",
                "This screen shows what the background service reports and changes nothing. An address is shown as text: select it to copy it by hand."
            }
            match state {
                InboundState::Loading => rsx! {
                    p { class: "screen-note", role: "status", "{reason}" }
                },
                InboundState::Empty => rsx! {
                    p { class: "hub-empty", "{reason}" }
                },
                InboundState::ErrorReading(_) | InboundState::Offline => rsx! {
                    div { class: "hub-error", role: "alert",
                        p { "{reason}" }
                        if let Some(action) = action {
                            button {
                                class: "primary",
                                r#type: "button",
                                onclick: move |_| on_event.call(InboundAction::Reload),
                                "{action.label}"
                            }
                        }
                    }
                },
                InboundState::List => rsx! {},
            }
            if show_list {
                div {
                    id: "{two_id}",
                    class: "inb-two",
                    onkeydown: move |e| {
                        // Escape closes the connection and gives the keyboard back to its row.
                        if e.key() == Key::Escape && is_open {
                            e.prevent_default();
                            on_event.call(InboundAction::Close);
                            if let Some(Some(target)) = open_index.and_then(|at| handles.peek().get(at).cloned()) {
                                spawn(async move {
                                    let _ = target.set_focus(true).await;
                                });
                            }
                        }
                    },
                    div { class: "inb-rows",
                        ul { class: "inb-items", "aria-label": "Connections",
                            for (index , view) in rows.iter().enumerate() {
                                ConnectionItem {
                                    key: "{index}",
                                    view: view.clone(),
                                    index,
                                    open: open_index == Some(index),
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
                        if more && state == InboundState::List {
                            button {
                                class: "text-button",
                                r#type: "button",
                                onclick: move |_| on_event.call(InboundAction::MoreConnections),
                                "Show more connections"
                            }
                        }
                    }
                    if let Some(open) = open {
                        EndpointPane { open, on_event }
                    }
                }
            }
            if show_guide {
                GuidanceView { chip }
            }
        }
    }
}

/// One row of the list of connections: a plain button that opens the connection.
#[component]
fn ConnectionItem(
    view: RowView,
    index: usize,
    open: bool,
    on_event: EventHandler<InboundAction>,
    on_mounted: EventHandler<(usize, Rc<MountedData>)>,
    on_arrow: EventHandler<(usize, String)>,
) -> Element {
    let position = index + 1;
    let label = format!("Open inbound endpoint {} (row {position})", view.name);
    let (click_id, key_id) = (view.id.clone(), view.id.clone());
    let button_id = format!("inb-row-{index}");
    let item_class = if open { "inb-item is-open" } else { "inb-item" };
    let current = if open { "true" } else { "false" };
    let waiting = view
        .waiting
        .filter(|n| *n > 0 || view.waiting_capped)
        .map(|n| queue_line(n, view.waiting_capped));
    rsx! {
        li { class: "{item_class}",
            button {
                id: "{button_id}",
                class: "conn-row",
                r#type: "button",
                "aria-label": "{label}",
                "aria-current": "{current}",
                onmounted: move |e| on_mounted.call((index, e.data())),
                onclick: move |_| on_event.call(InboundAction::Open(click_id.clone())),
                onkeydown: move |e| {
                    if e.key() == Key::Enter || e.key() == Key::Character(" ".to_owned()) {
                        // The button's own activation does the same; opening is idempotent.
                        e.prevent_default();
                        on_event.call(InboundAction::Open(key_id.clone()));
                        return;
                    }
                    let key = e.key().to_string();
                    if matches!(key.as_str(), "ArrowDown" | "ArrowUp" | "Home" | "End") {
                        e.prevent_default();
                        on_arrow.call((index, key));
                    }
                },
                span { class: "screen-text conn-name", "{view.name}" }
                span { class: "screen-note screen-text", "{view.kind}" }
            }
            span { class: "chip chip-{view.chip.tone()}", "{view.chip.label()}" }
            if let Some(waiting) = waiting {
                span { class: "screen-note", "{waiting}" }
            }
        }
    }
}

// ---- the state-holding layer ------------------------------------------------------------------

/// The Unix seconds now (the screen's clock; tests give their own).
fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The signals the screen's state lives in. `Copy`, so a spawned call can hold them.
#[derive(Clone, Copy)]
pub(crate) struct Sig {
    model: Signal<InboundModel>,
    /// A read from the start is in flight: another is ignored (a double click reads once).
    reading: Signal<bool>,
    /// The clock, in Unix seconds.
    clock: fn() -> u64,
}

impl Sig {
    /// New state; call it from a component (it makes signals).
    pub(crate) fn new() -> Self {
        Self::with_clock(now_secs)
    }

    /// New state with another clock (tests).
    pub(crate) fn with_clock(clock: fn() -> u64) -> Self {
        Self {
            model: use_signal(InboundModel::new),
            reading: use_signal(|| false),
            clock,
        }
    }
}

/// Read the first page of the open connection's log, under `generation`.
async fn read_log_first(
    api: &Rc<dyn AutomationApi>,
    mut sig: Sig,
    id: &ConnectionName,
    generation: u64,
) {
    let result = api
        .deliveries(id, None, PageRequest::control(LOG_PAGE_ROWS), None)
        .await;
    sig.model.write().apply_log_first(id, generation, result);
}

/// The first read: the status (a failure to reach the service ends it), then the list, then the
/// log of the connection that is open (or of the only one there is).
pub(crate) async fn read_all(api: Rc<dyn AutomationApi>, mut sig: Sig) {
    sig.reading.set(true);
    sig.model.write().begin_read(true);
    let generation = sig.model.peek().list_generation();
    let status = api.hooks_status().await;
    let now = (sig.clock)();
    sig.model.write().apply_status(generation, status, now);
    if sig.model.peek().state() == InboundState::Offline {
        sig.reading.set(false);
        return;
    }
    match api
        .list_connections(PageRequest::control(CONNECTION_PAGE_ROWS), None)
        .await
    {
        Ok(page) => sig.model.write().apply_page(generation, &page),
        Err(error) => sig.model.write().fail(&error),
    }
    sig.model.write().close_if_gone();
    let auto = sig.model.write().auto_open();
    let opened = auto.or_else(|| sig.model.peek().open_name().cloned());
    if let Some(id) = opened {
        let generation = sig.model.peek().generation();
        read_log_first(&api, sig, &id, generation).await;
    }
    sig.reading.set(false);
}

/// One periodic read. With connections listed: the status, and the first page of the open log. With
/// none listed (the Empty state): the first page of connections, and a full read when one has
/// appeared. A read that is already running from the start wins; a failure changes nothing but marks
/// the counters older, and a service that cannot be reached ends the round (nothing else is asked).
pub(crate) async fn refresh(api: &Rc<dyn AutomationApi>, mut sig: Sig) {
    if *sig.reading.peek() {
        return;
    }
    if sig.model.peek().state() == InboundState::Empty {
        let listed = api
            .list_connections(PageRequest::control(CONNECTION_PAGE_ROWS), None)
            .await;
        if listed.is_ok_and(|page| !page.items().is_empty()) {
            read_all(api.clone(), sig).await;
        }
        return;
    }
    let (listed, generation) = {
        let model = sig.model.peek();
        (model.list_generation(), model.generation())
    };
    let open = sig.model.peek().open_name().cloned();
    let status = api.hooks_status().await;
    let now = (sig.clock)();
    sig.model.write().apply_status(listed, status, now);
    if sig.model.peek().state() == InboundState::Offline {
        return;
    }
    if let Some(id) = open {
        let result = api
            .deliveries(&id, None, PageRequest::control(LOG_PAGE_ROWS), None)
            .await;
        sig.model.write().apply_log_refresh(&id, generation, result);
    }
}

/// Read again when [`next_refresh`] says so. Ends with the component (it is a task of its scope).
async fn refresh_loop(api: Rc<dyn AutomationApi>, sig: Sig) {
    loop {
        let wait = {
            let model = sig.model.peek();
            next_refresh(model.state(), model.listening())
        };
        tokio::time::sleep(wait.unwrap_or(WAKE)).await;
        let due = {
            let model = sig.model.peek();
            next_refresh(model.state(), model.listening()).is_some()
        };
        if due {
            refresh(&api, sig).await;
        }
    }
}

/// One thing the person did, as reads. [`InboundAction::OpenConnections`] is the parent's: it
/// switches the tab.
pub(crate) async fn handle(api: Rc<dyn AutomationApi>, mut sig: Sig, what: InboundAction) {
    match what {
        InboundAction::Reload | InboundAction::MoreConnections if *sig.reading.peek() => {}
        InboundAction::Reload => read_all(api, sig).await,
        InboundAction::MoreConnections => {
            let after = sig.model.peek().next().cloned();
            if let Some(after) = after {
                sig.reading.set(true);
                let generation = sig.model.peek().list_generation();
                match api
                    .list_connections(PageRequest::control(CONNECTION_PAGE_ROWS), Some(after))
                    .await
                {
                    Ok(page) => sig.model.write().apply_page(generation, &page),
                    Err(error) => sig.model.write().fail(&error),
                }
                sig.reading.set(false);
            }
        }
        InboundAction::Open(id) => {
            // Already open (Enter on its row and the click it also makes): nothing to read.
            if sig.model.peek().is_open(&id) {
                return;
            }
            if !sig.model.write().open(&id) {
                return;
            }
            let generation = sig.model.peek().generation();
            read_log_first(&api, sig, &id, generation).await;
        }
        InboundAction::Close => sig.model.write().close(),
        InboundAction::MoreLog => {
            let (id, after, generation) = {
                let model = sig.model.peek();
                let after: Option<Cursor> = model.log().and_then(|l| l.next().cloned());
                (model.open_name().cloned(), after, model.generation())
            };
            if let (Some(id), Some(after)) = (id, after) {
                let result = api
                    .deliveries(
                        &id,
                        None,
                        PageRequest::control(LOG_PAGE_ROWS),
                        Some(after.clone()),
                    )
                    .await;
                sig.model
                    .write()
                    .apply_log_more(&id, generation, &after, result);
            }
        }
        InboundAction::ReloadLog => {
            let Some(id) = sig.model.peek().open_name().cloned() else {
                return;
            };
            sig.model.write().restart_log();
            let generation = sig.model.peek().generation();
            read_log_first(&api, sig, &id, generation).await;
        }
        InboundAction::OpenConnections => {}
    }
}

/// The screen drawn from the state in `sig`.
pub(crate) fn inbound_element(sig: Sig, on_event: EventHandler<InboundAction>) -> Element {
    let model = sig.model.read();
    let now = (sig.clock)();
    let open = model.endpoint(now).map(|endpoint| OpenView {
        endpoint,
        log: model.log().cloned(),
        read_note: read_note(model.read_at()),
    });
    rsx! {
        InboundView {
            state: model.state(),
            rows: model.row_views(),
            more: model.next().is_some(),
            open,
            on_event,
        }
    }
}

/// The screen of the installed host: reads when it appears, reads again now and then, and turns
/// each action into reads. [`InboundAction::OpenConnections`] goes to `on_open_connections`.
#[component]
pub(crate) fn InboundPanel(
    #[props(default)] on_open_connections: Option<EventHandler<()>>,
) -> Element {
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
    inbound_element(
        sig,
        EventHandler::new(move |action| match (&action, on_open_connections) {
            (InboundAction::OpenConnections, Some(open)) => open.call(()),
            (InboundAction::OpenConnections, None) => {}
            _ => {
                spawn(handle(api.clone(), sig, action));
            }
        }),
    )
}
