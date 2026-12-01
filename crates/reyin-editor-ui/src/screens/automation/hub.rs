//! The Automations hub: the flow list with each flow's status and a switch, one Pause
//! automation button (and Resume), the connections with Quarantine and Release, and a footer
//! about the listener.
//!
//! Two layers, as every screen of this workspace:
//!
//! * [`HubView`] draws what it is given and reports what the person did as a [`HubEvent`]. It
//!   holds no API, so a test gives it hostile text in any field and looks at the result
//!   (`assert_corpus_inert`).
//! * [`FlowsHub`] owns the state ([`HubModel`], the connections, the footer), reads through the
//!   installed host's [`AutomationApi`] and turns each event into one call. Resume and Release
//!   are asked of the daemon through the host, which shows the native confirmation; this layer
//!   never makes a confirmation and a click here is not one.
//!
//! Every text from the daemon is a `DisplayText` shown as a text node. A failed call shows the
//! fixed sentence of its kind, never daemon text (the error rule of `host/control/hub.rs`). No
//! `eval`, no URL built from data.

use super::builder::BuilderTarget;
use super::import::ImportSource;
use crate::host;
use crate::ui::card::Card;
use crate::ui::dialog::Dialog;
use dioxus::prelude::*;
use reyin_editor_core::screens::automation::hub::{
    CONNECTION_PAGE_ROWS, ConnectionName, FLOW_PAGE_ROWS, FlowId, FlowRow, FlowState, HooksStatus,
    LastRun, Outcome, format_utc,
};
use reyin_editor_core::screens::automation::model::{
    ConnectionView, HubModel, HubNotice, HubState, PauseState, merge_connections, row_step,
};
use reyin_editor_core::screens::{ApiErrorKind, AutomationApi, Cursor, PageRequest};
use std::rc::Rc;

/// What the person did on the hub.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum HubEvent {
    /// Try again after an error, or read the next page of flows.
    Read,
    /// Read the next page of connections.
    MoreConnections,
    /// Set a flow on (`true`) or off. It carries the wanted state, not "flip it", so the same
    /// activation arriving twice (a key press and the click it also makes) asks for the same thing.
    Toggle(FlowId, bool),
    /// Ask to delete a flow: opens the dialog.
    AskDelete(FlowId),
    /// Close the delete dialog without deleting.
    CancelDelete,
    /// Delete the flow the dialog is about.
    ConfirmDelete,
    /// Pause all automation.
    Pause,
    /// Resume all automation (the host asks the native dialog).
    Resume,
    /// Quarantine a connection.
    Quarantine(ConnectionName),
    /// Release a connection (the host asks the native dialog).
    Release(ConnectionName),
    /// Open the builder for a new flow.
    Create,
    /// Open the builder for a flow.
    Edit(FlowId),
    /// Open the builder for a copy of a flow, to be saved as a new one.
    Duplicate(FlowId),
    /// Open the import wizard for a new file.
    Import,
    /// Open the review of a flow the service holds for approval.
    Review(FlowId),
    /// Save a flow as a file (opens the native save dialog).
    Export(FlowId),
}

/// One row of the flow table.
#[component]
fn FlowRowView(
    row: FlowRow,
    index: usize,
    busy: bool,
    on_event: EventHandler<HubEvent>,
    on_mounted: EventHandler<(usize, Rc<MountedData>)>,
    on_arrow: EventHandler<(usize, String)>,
) -> Element {
    let status = row.status();
    let trigger = row.trigger_line();
    let last = row.last_run_line();
    let problem = row.problem();
    // The name says what pressing does and which row it is (two flows may share a name); the
    // state is in the chip beside it. It is a plain button: its visible words are in its name.
    let position = index + 1;
    let switch_label = format!(
        "{} flow {} (row {position})",
        if row.enabled { "Turn off" } else { "Turn on" },
        row.name
    );
    let delete_label = format!("Delete flow {} (row {position})", row.name);
    let switch_class = if row.enabled {
        "flow-switch is-on"
    } else {
        "flow-switch"
    };
    let (toggle_id, key_id, delete_id) = (row.id.clone(), row.id.clone(), row.id.clone());
    let (edit_id, copy_id) = (row.id.clone(), row.id.clone());
    let (review_id, export_id) = (row.id.clone(), row.id.clone());
    // A flow with a revision held for approval can be reviewed; a flow with a stored revision can
    // be saved as a file (a flow that is only held has nothing stored to export).
    let reviewable = row.held || row.state == FlowState::ImportedInactive;
    let exportable = row.state != FlowState::ImportedInactive;
    let review_label = format!("Review and approve flow {} (row {position})", row.name);
    let export_label = format!("Export flow {} (row {position})", row.name);
    let edit_label = format!("Edit flow {} (row {position})", row.name);
    let copy_label = format!("Duplicate flow {} (row {position})", row.name);
    let want = !row.enabled;
    let switch_dom = format!("flow-switch-{index}");
    rsx! {
        tr { class: "flow-row",
            th { scope: "row", class: "flow-name",
                span { class: "screen-text", "{row.name}" }
            }
            td { "{trigger}" }
            td {
                if let Some(last) = last {
                    "{last}"
                } else {
                    span { class: "screen-note", "Not read yet" }
                }
            }
            td {
                span { class: "chip chip-{status.tone()}", "{status.label()}" }
                if let Some(problem) = problem {
                    p { class: "flow-problem", "{problem}" }
                }
            }
            td { class: "flow-actions",
                button {
                    id: "{switch_dom}",
                    class: "{switch_class}",
                    r#type: "button",
                    "aria-label": "{switch_label}",
                    disabled: busy,
                    onmounted: move |e| on_mounted.call((index, e.data())),
                    onclick: move |_| on_event.call(HubEvent::Toggle(toggle_id.clone(), want)),
                    onkeydown: move |e| {
                        if e.key() == Key::Enter || e.key() == Key::Character(" ".to_owned()) {
                            // The button's own activation does the same; the event is idempotent.
                            e.prevent_default();
                            on_event.call(HubEvent::Toggle(key_id.clone(), want));
                            return;
                        }
                        let key = e.key().to_string();
                        if matches!(key.as_str(), "ArrowDown" | "ArrowUp" | "Home" | "End") {
                            e.prevent_default();
                            on_arrow.call((index, key));
                        }
                    },
                    if row.enabled {
                        "Turn off"
                    } else {
                        "Turn on"
                    }
                }
                if reviewable {
                    button {
                        class: "primary",
                        r#type: "button",
                        "aria-label": "{review_label}",
                        disabled: busy,
                        onclick: move |_| on_event.call(HubEvent::Review(review_id.clone())),
                        "Review and approve"
                    }
                }
                button {
                    class: "text-button",
                    r#type: "button",
                    "aria-label": "{edit_label}",
                    disabled: busy,
                    onclick: move |_| on_event.call(HubEvent::Edit(edit_id.clone())),
                    "Edit"
                }
                button {
                    class: "text-button",
                    r#type: "button",
                    "aria-label": "{copy_label}",
                    disabled: busy,
                    onclick: move |_| on_event.call(HubEvent::Duplicate(copy_id.clone())),
                    "Duplicate"
                }
                if exportable {
                    button {
                        class: "text-button",
                        r#type: "button",
                        "aria-label": "{export_label}",
                        disabled: busy,
                        onclick: move |_| on_event.call(HubEvent::Export(export_id.clone())),
                        "Export"
                    }
                }
                button {
                    class: "text-button",
                    r#type: "button",
                    "aria-label": "{delete_label}",
                    disabled: busy,
                    onclick: move |_| on_event.call(HubEvent::AskDelete(delete_id.clone())),
                    "Delete"
                }
            }
        }
    }
}

/// One connection of the card.
#[component]
fn ConnectionLine(view: ConnectionView, busy: bool, on_event: EventHandler<HubEvent>) -> Element {
    let chip = view.chip();
    let queue = view.queue_line();
    let (quarantine_id, release_id) = (view.row.id.clone(), view.row.id.clone());
    let quarantine_label = format!("Quarantine {}", view.row.name);
    let release_label = format!("Release {}", view.row.name);
    rsx! {
        li { class: "conn-line",
            span { class: "screen-text conn-name", "{view.row.name}" }
            span { class: "screen-note", "{view.row.preset}" }
            if let Some(chip) = chip {
                span { class: "chip chip-attention", "{chip}" }
            }
            if let Some(queue) = queue {
                span { class: "screen-note", "{queue}" }
            }
            if view.can_quarantine() {
                button {
                    class: "text-button",
                    r#type: "button",
                    "aria-label": "{quarantine_label}",
                    disabled: busy,
                    onclick: move |_| on_event.call(HubEvent::Quarantine(quarantine_id.clone())),
                    "Quarantine"
                }
            }
            if view.can_release() {
                button {
                    class: "text-button",
                    r#type: "button",
                    "aria-label": "{release_label}",
                    disabled: busy,
                    onclick: move |_| on_event.call(HubEvent::Release(release_id.clone())),
                    "Release"
                }
            }
        }
    }
}

/// The footer: the listener's state and address, the rejected count, the last verified delivery
/// and the daemon's warnings.
#[component]
fn HubFooter(hooks: HooksStatus) -> Element {
    let rejected = hooks.rejected_total();
    let verified = hooks.last_verified_at().map(format_utc);
    let state = hooks.listener.state.label();
    // Deliveries held by a pause, a quarantine or a disabled flow are dropped without a run once
    // they pass the retention: say so, with a fixed sentence and a number.
    let expiring = (hooks.held_expiring > 0).then(|| {
        format!(
            "{} recorded {} will expire before {} printed and then be dropped. A pause, a quarantine or a disabled flow holds them.",
            hooks.held_expiring,
            if hooks.held_expiring == 1 { "delivery" } else { "deliveries" },
            if hooks.held_expiring == 1 { "it is" } else { "they are" },
        )
    });
    rsx! {
        footer { class: "hub-footer", "aria-label": "Listener status",
            p { class: "screen-note",
                "Listener: {state}"
                if let Some(bind) = &hooks.listener.bind {
                    " on "
                    span { class: "screen-text", "{bind}" }
                }
                " \u{00B7} Rejected deliveries: {rejected}"
                if let Some(verified) = verified {
                    " \u{00B7} Last verified delivery: {verified}"
                }
            }
            if let Some(expiring) = expiring {
                p { class: "hub-expiring", "{expiring}" }
            }
            if !hooks.warnings.is_empty() {
                ul { class: "hub-warnings",
                    for warning in hooks.warnings.iter().take(3) {
                        li { class: "screen-text", "{warning}" }
                    }
                }
            }
        }
    }
}

/// The hub, drawn from what it is given.
#[component]
pub(crate) fn HubView(
    state: HubState,
    rows: Vec<FlowRow>,
    has_more: bool,
    more_connections: bool,
    pause: PauseState,
    notice: Option<HubNotice>,
    connections: Vec<ConnectionView>,
    hooks: Option<HooksStatus>,
    delete_ask: Option<FlowRow>,
    busy: bool,
    on_event: EventHandler<HubEvent>,
) -> Element {
    // The switches' handles, so the arrow keys can move the keyboard between rows.
    let mut handles = use_signal(Vec::<Option<Rc<MountedData>>>::new);
    let count = rows.len();
    let buttons = pause.buttons();
    let pause_note = pause.note();
    let reason = state.reason();
    // Dynamic, so the dialog body has an id a test can find (a static one lives in the template).
    let delete_body = "flow-delete-body";
    let action = state.action();
    rsx! {
        section { class: "hub", "aria-label": "Flows",
            div { class: "hub-bar",
                h2 { class: "hub-title", "Flows" }
                button {
                    id: "hub-create",
                    class: "primary",
                    r#type: "button",
                    onclick: move |_| on_event.call(HubEvent::Create),
                    "Create a flow"
                }
                button {
                    id: "hub-import",
                    class: "text-button",
                    r#type: "button",
                    onclick: move |_| on_event.call(HubEvent::Import),
                    "Import a flow\u{2026}"
                }
                div { class: "hub-pause",
                    if buttons.pause {
                        button {
                            id: "hub-pause",
                            class: "pause-button",
                            r#type: "button",
                            disabled: busy,
                            onclick: move |_| on_event.call(HubEvent::Pause),
                            "Pause automation"
                        }
                    }
                    if buttons.resume {
                        button {
                            id: "hub-resume",
                            class: "pause-button",
                            r#type: "button",
                            disabled: busy,
                            onclick: move |_| on_event.call(HubEvent::Resume),
                            "Resume automation"
                        }
                    }
                }
            }
            if let Some(note) = pause_note {
                p { class: "screen-note hub-pause-note", "{note}" }
            }
            if let Some(notice) = notice {
                p {
                    class: "hub-notice",
                    role: "status",
                    tabindex: "-1",
                    // After a delete the button that had the keyboard is gone: take it here.
                    onmounted: move |e| {
                        if notice == HubNotice::Deleted {
                            let target = e.data();
                            spawn(async move {
                                let _ = target.set_focus(true).await;
                            });
                        }
                    },
                    "{notice.sentence()}"
                }
            }
            match state {
                HubState::Loading => rsx! {
                    p { class: "screen-note", role: "status", "{reason}" }
                },
                HubState::Empty => rsx! {
                    p { class: "hub-empty", "{reason}" }
                },
                HubState::ErrorReading(_) => rsx! {
                    div { class: "hub-error", role: "alert",
                        p { "{reason}" }
                        if let Some(action) = action {
                            button {
                                class: "primary",
                                r#type: "button",
                                onclick: move |_| on_event.call(HubEvent::Read),
                                "{action.label}"
                            }
                        }
                    }
                },
                HubState::List => rsx! {},
            }
            if count > 0 {
                div { class: "flow-table-wrap",
                    table { class: "flow-table",
                        caption { class: "sr-only", "Flows" }
                        thead {
                            tr {
                                th { scope: "col", "Flow" }
                                th { scope: "col", "Starts when" }
                                th { scope: "col", "Last run" }
                                th { scope: "col", "Status" }
                                th { scope: "col", "Actions" }
                            }
                        }
                        tbody {
                            for (index , row) in rows.iter().enumerate() {
                                FlowRowView {
                                    key: "{index}",
                                    row: row.clone(),
                                    index,
                                    busy,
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
                if has_more && state == HubState::List {
                    button {
                        class: "text-button",
                        r#type: "button",
                        onclick: move |_| on_event.call(HubEvent::Read),
                        "Show more flows"
                    }
                }
            }
            if !connections.is_empty() {
                Card { id: "automation-connections", title: "Connections".to_string(),
                    ul { class: "conn-list",
                        for (index , view) in connections.iter().enumerate() {
                            ConnectionLine { key: "{index}", view: view.clone(), busy, on_event }
                        }
                    }
                    if more_connections {
                        button {
                            class: "text-button",
                            r#type: "button",
                            onclick: move |_| on_event.call(HubEvent::MoreConnections),
                            "Show more connections"
                        }
                    }
                }
            }
            if let Some(hooks) = hooks {
                HubFooter { hooks }
            }
            if let Some(row) = delete_ask {
                Dialog {
                    id: "flow-delete-dialog",
                    title: "Delete this flow?".to_string(),
                    on_close: move |_| on_event.call(HubEvent::CancelDelete),
                    footer: rsx! {
                        button {
                            class: "text-button",
                            r#type: "button",
                            onclick: move |_| on_event.call(HubEvent::CancelDelete),
                            "Cancel"
                        }
                        button {
                            class: "primary",
                            r#type: "button",
                            onclick: move |_| on_event.call(HubEvent::ConfirmDelete),
                            "Delete flow"
                        }
                    },
                    // Escape closes the dialog (the native cancel event does too; both only close).
                    div {
                        id: "{delete_body}",
                        onkeydown: move |e| {
                            if e.key() == Key::Escape {
                                e.prevent_default();
                                on_event.call(HubEvent::CancelDelete);
                            }
                        },
                        p {
                            "\u{201C}"
                            span { class: "screen-text", "{row.name}" }
                            "\u{201D} will be deleted. Its run history is kept."
                        }
                    }
                }
            }
        }
    }
}

// ---- the state-holding layer ----------------------------------------------------------------------

/// The signals the hub's state lives in. `Copy`, so a spawned call can hold them.
#[derive(Clone, Copy)]
pub(crate) struct Sig {
    model: Signal<HubModel>,
    hooks: Signal<Option<HooksStatus>>,
    connections: Signal<Vec<ConnectionView>>,
    notice: Signal<Option<HubNotice>>,
    busy: Signal<bool>,
    /// Where the next page of connections starts.
    conn_next: Signal<Option<Cursor>>,
    /// A read is in flight: another "read more" is ignored (a double click reads once).
    reading: Signal<bool>,
}

impl Sig {
    /// New state; call it from a component (it makes signals).
    pub(crate) fn new() -> Self {
        Self {
            model: use_signal(HubModel::new),
            hooks: use_signal(|| None),
            connections: use_signal(Vec::new),
            notice: use_signal(|| None),
            busy: use_signal(|| false),
            conn_next: use_signal(|| None),
            reading: use_signal(|| false),
        }
    }
}

/// Read one page of flows, then the last run of each new row (sequential; the first transport
/// error stops the reading of runs, the rows stay).
async fn read_flows(api: &Rc<dyn AutomationApi>, mut sig: Sig) {
    let after = sig.model.peek().next().cloned();
    sig.model.write().begin_read();
    match api
        .list_flows(PageRequest::control(FLOW_PAGE_ROWS), after)
        .await
    {
        Ok(page) => {
            let ids: Vec<FlowId> = page.items().iter().map(|r| r.id.clone()).collect();
            sig.model.write().apply_page(page);
            for id in ids {
                match api.last_run(&id).await {
                    Ok(run) => sig
                        .model
                        .write()
                        .set_last(&id, run.map_or(LastRun::Never, LastRun::Ran)),
                    Err(e) if e.kind == ApiErrorKind::Transport => break,
                    Err(_) => {}
                }
            }
        }
        Err(error) => sig.model.write().fail(&error),
    }
}

/// Read the footer (and the pause state it may show), then the first page of connections. A
/// failure leaves what was there; the flow list does not depend on either.
async fn read_side(api: &Rc<dyn AutomationApi>, mut sig: Sig) {
    // The pause state is read from the daemon (`automation.status`). A daemon without that read
    // leaves it unknown, and a poller of `hooks.status` that reports the engine paused then says so.
    let paused = api.automation_paused().await;
    if let Ok(paused) = &paused {
        sig.model.write().pause = if *paused {
            PauseState::Paused
        } else {
            PauseState::Running
        };
    }
    let status = api.hooks_status().await.ok();
    if let (Err(_), Some(status)) = (&paused, &status) {
        let observed = sig.model.peek().pause.observe(status);
        sig.model.write().pause = observed;
    }
    *sig.hooks.write() = status;
    read_connections(api, sig, None).await;
}

/// Read one page of connections (the first when `after` is `None`) with their quarantine state.
/// The cursor of the next page is kept, so a connection beyond the first page can be reached.
async fn read_connections(api: &Rc<dyn AutomationApi>, mut sig: Sig, after: Option<Cursor>) {
    let first = after.is_none();
    let Ok(page) = api
        .list_connections(PageRequest::control(CONNECTION_PAGE_ROWS), after)
        .await
    else {
        return;
    };
    let hooks = sig.hooks.peek().clone();
    let views: Vec<ConnectionView> = page
        .items()
        .iter()
        .map(|row| ConnectionView {
            queue_depth: hooks.as_ref().and_then(|s| s.queue_depth(&row.id)),
            queue_capped: hooks
                .as_ref()
                .is_some_and(|s| s.queue_depth_capped(&row.id)),
            row: row.clone(),
            quarantined: None,
        })
        .collect();
    // A page read twice (two overlapping reads, a retry) adds each connection once.
    let mut list = if first {
        Vec::new()
    } else {
        sig.connections.peek().clone()
    };
    let added = merge_connections(&mut list, views);
    let to_ask: Vec<(usize, ConnectionName)> = added
        .iter()
        .map(|i| (*i, list[*i].row.id.clone()))
        .collect();
    *sig.connections.write() = list;
    *sig.conn_next.write() = page.next.clone();
    for (index, id) in to_ask {
        match api.connection_quarantined(&id).await {
            Ok(state) => {
                if let Some(shown) = sig.connections.write().get_mut(index) {
                    shown.quarantined = Some(state);
                }
            }
            Err(e) if e.kind == ApiErrorKind::Transport => break,
            Err(_) => {}
        }
    }
}

/// The first read of the hub.
pub(crate) async fn read_all(api: Rc<dyn AutomationApi>, mut sig: Sig) {
    sig.reading.set(true);
    read_flows(&api, sig).await;
    read_side(&api, sig).await;
    sig.reading.set(false);
}

/// Record that a connection was quarantined or released.
fn set_quarantined(mut sig: Sig, name: &ConnectionName, on: bool) {
    for view in sig.connections.write().iter_mut() {
        if &view.row.id == name {
            view.quarantined = Some(on);
        }
    }
}

/// One person action, as one call. Resume and Release are confirmed by the host, in a native
/// dialog; a `Declined` answer changes nothing.
pub(crate) async fn handle(api: Rc<dyn AutomationApi>, mut sig: Sig, event: HubEvent) {
    match event {
        HubEvent::Read | HubEvent::MoreConnections if *sig.reading.peek() => {}
        HubEvent::Read => {
            sig.reading.set(true);
            read_flows(&api, sig).await;
            sig.reading.set(false);
        }
        HubEvent::MoreConnections => {
            let after = sig.conn_next.peek().clone();
            if after.is_some() {
                sig.reading.set(true);
                read_connections(&api, sig, after).await;
                sig.reading.set(false);
            }
        }
        // Opening the builder is the parent's: `FlowsHub` turns these into a route.
        HubEvent::Create
        | HubEvent::Edit(_)
        | HubEvent::Duplicate(_)
        | HubEvent::Import
        | HubEvent::Review(_) => {}
        HubEvent::AskDelete(id) => sig.model.write().ask_delete(&id),
        HubEvent::CancelDelete => sig.model.write().cancel_delete(),
        _ if *sig.busy.peek() => {}
        HubEvent::ConfirmDelete => {
            let Some(id) = sig.model.write().confirm_delete() else {
                return;
            };
            sig.busy.set(true);
            match api.delete_flow(&id).await {
                Ok(()) => {
                    sig.model.write().remove(&id);
                    sig.notice.set(Some(HubNotice::Deleted));
                }
                Err(e) => sig.notice.set(Some(HubNotice::for_error(&e))),
            }
            sig.busy.set(false);
        }
        HubEvent::Toggle(id, enabled) => {
            if sig.model.peek().row(&id).is_none() {
                return;
            }
            sig.busy.set(true);
            match api.set_flow_enabled(&id, enabled).await {
                Ok(()) => {
                    sig.model.write().set_enabled(&id, enabled);
                    sig.notice.set(Some(if enabled {
                        HubNotice::TurnedOn
                    } else {
                        HubNotice::TurnedOff
                    }));
                }
                Err(e) => sig.notice.set(Some(HubNotice::for_error(&e))),
            }
            sig.busy.set(false);
        }
        HubEvent::Export(id) => {
            use reyin_editor_core::screens::automation::import::ExportOutcome;
            sig.busy.set(true);
            match api.export_flow(&id).await {
                Ok(ExportOutcome::Saved) => sig.notice.set(Some(HubNotice::Exported)),
                Ok(ExportOutcome::Cancelled) => sig.notice.set(Some(HubNotice::NothingChanged)),
                Err(e) => sig.notice.set(Some(HubNotice::for_error(&e))),
            }
            sig.busy.set(false);
        }
        HubEvent::Pause => {
            sig.busy.set(true);
            match api.pause_automation().await {
                Ok(()) => {
                    sig.model.write().pause = PauseState::Paused;
                    sig.notice.set(Some(HubNotice::Paused));
                }
                Err(e) => sig.notice.set(Some(HubNotice::for_error(&e))),
            }
            sig.busy.set(false);
        }
        HubEvent::Resume => {
            sig.busy.set(true);
            match api.resume_automation().await {
                Ok(Outcome::Done) => {
                    sig.model.write().pause = PauseState::Running;
                    sig.notice.set(Some(HubNotice::Resumed));
                }
                Ok(Outcome::Declined) => sig.notice.set(Some(HubNotice::NothingChanged)),
                Err(e) => sig.notice.set(Some(HubNotice::for_error(&e))),
            }
            sig.busy.set(false);
        }
        HubEvent::Quarantine(name) => {
            sig.busy.set(true);
            match api.quarantine_connection(&name).await {
                Ok(()) => {
                    set_quarantined(sig, &name, true);
                    sig.notice.set(Some(HubNotice::Quarantined));
                }
                Err(e) => sig.notice.set(Some(HubNotice::for_error(&e))),
            }
            sig.busy.set(false);
        }
        HubEvent::Release(name) => {
            sig.busy.set(true);
            match api.release_connection(&name).await {
                Ok(Outcome::Done) => {
                    set_quarantined(sig, &name, false);
                    sig.notice.set(Some(HubNotice::Released));
                }
                Ok(Outcome::Declined) => sig.notice.set(Some(HubNotice::NothingChanged)),
                Err(e) => sig.notice.set(Some(HubNotice::for_error(&e))),
            }
            sig.busy.set(false);
        }
    }
}

/// The hub drawn from the state in `sig`.
pub(crate) fn hub_element(sig: Sig, on_event: EventHandler<HubEvent>) -> Element {
    let snapshot = sig.model.read();
    rsx! {
        HubView {
            state: snapshot.state(),
            rows: snapshot.rows().to_vec(),
            has_more: snapshot.has_more(),
            more_connections: (sig.conn_next)().is_some(),
            pause: snapshot.pause,
            notice: (sig.notice)(),
            connections: (sig.connections)(),
            hooks: (sig.hooks)(),
            delete_ask: snapshot.pending_delete().cloned(),
            busy: (sig.busy)(),
            on_event,
        }
    }
}

/// The hub of the installed host: reads when it appears and turns each event into a call. The
/// events that open the builder go to `on_open`.
#[component]
pub(crate) fn FlowsHub(
    #[props(default)] on_open: Option<EventHandler<BuilderTarget>>,
    #[props(default)] on_import: Option<EventHandler<ImportSource>>,
) -> Element {
    let api = use_hook(|| host::installed().map(|h| h.automation));
    let sig = Sig::new();
    use_hook({
        let api = api.clone();
        move || {
            if let Some(api) = api {
                spawn(read_all(api, sig));
            }
        }
    });
    let Some(api) = api else {
        return rsx! {};
    };
    hub_element(
        sig,
        EventHandler::new(move |event| {
            let import = match &event {
                HubEvent::Import => Some(ImportSource::New),
                HubEvent::Review(id) => Some(ImportSource::Held(id.clone())),
                _ => None,
            };
            if let Some(source) = import {
                if let Some(open) = on_import {
                    open.call(source);
                }
                return;
            }
            let target = match &event {
                HubEvent::Create => Some(BuilderTarget::New),
                HubEvent::Edit(id) => Some(BuilderTarget::Open(id.clone())),
                HubEvent::Duplicate(id) => Some(BuilderTarget::Duplicate(id.clone())),
                _ => None,
            };
            match (target, on_open) {
                (Some(target), Some(open)) => open.call(target),
                (Some(_), None) => {}
                (None, _) => {
                    spawn(handle(api.clone(), sig, event));
                }
            }
        }),
    )
}
