//! The Connections screen (mockup P-26, UI plan 3.3): the connections the background
//! service knows, one in detail, and how to set one up. **Read only.** Connections are defined in
//! the service's settings file and their secrets are set outside Reyin, so the screen has no
//! secret entry, no replace or remove, no test and no editor, and it makes no mutating call. The
//! mockup draws those controls; they are left out here.
//!
//! Two layers, as every screen of this workspace:
//!
//! * [`ConnectionsView`] draws what it is given and reports what the person did as a
//!   [`ConnectionsAction`]. It holds no API, so a test gives it hostile text in any field.
//! * [`ConnectionsPanel`] owns the state ([`ConnectionsModel`]), reads through the installed
//!   host's [`AutomationApi`] (`connection.list`, `connection.get`, `hooks.status`: all reads) and
//!   turns each action into reads. Quarantine and Release stay in the hub; this screen only points
//!   to it.
//!
//! Every text from the service is a `DisplayText` shown as a text node. A failed call shows the
//! fixed sentence of its kind. No `eval`, no URL built from data, no secret anywhere: a secret is
//! only ever a yes or a no (`secret_present`).

mod detail;
mod guide;
mod list;

use crate::host;
use dioxus::prelude::*;
use reyin_editor_core::screens::automation::connections_model::{
    ConnectionsAction, ConnectionsModel, ConnectionsState, READ_ONLY_NOTE, row_step,
};
use reyin_editor_core::screens::automation::hub::{CONNECTION_PAGE_ROWS, HooksStatus};
use reyin_editor_core::screens::automation::model::ConnectionView;
use reyin_editor_core::screens::{ApiErrorKind, AutomationApi, Cursor, PageRequest};
use std::rc::Rc;

pub(crate) use detail::DetailPane;
pub(crate) use guide::SetupGuideView;
use list::ConnectionItem;

#[cfg(test)]
mod tests;

/// A small view of one connection for the adapter's tests (`host/control/connections_tests.rs`,
/// which is Unix only: it talks to a fake service on a Unix socket).
#[cfg(all(test, unix))]
pub(crate) mod tests_support {
    use super::ConnectionsView;
    use dioxus::prelude::*;
    use reyin_editor_core::screens::automation::connections::ConnectionDetail;
    use reyin_editor_core::screens::automation::connections_model::{
        ConnectionsAction, ConnectionsState, Detail,
    };
    use reyin_editor_core::screens::automation::hub::ConnectionRow;
    use reyin_editor_core::screens::automation::model::ConnectionView;

    /// The screen with `detail` open on a one-row list.
    pub(crate) fn shown(detail: ConnectionDetail) -> Element {
        let row = ConnectionView {
            row: ConnectionRow {
                id: detail.id.clone(),
                name: detail.name.clone(),
                preset: detail.preset.clone(),
                secret_present: true,
                flows: 1,
            },
            quarantined: detail.quarantined,
            queue_depth: None,
            queue_capped: false,
        };
        rsx! {
            ConnectionsView {
                state: ConnectionsState::List,
                rows: vec![row],
                more: false,
                detail: Detail::Shown(Box::new(detail)),
                on_event: |_: ConnectionsAction| {},
            }
        }
    }
}

/// The connections screen, drawn from what it is given.
#[component]
pub(crate) fn ConnectionsView(
    state: ConnectionsState,
    rows: Vec<ConnectionView>,
    more: bool,
    detail: reyin_editor_core::screens::automation::connections_model::Detail,
    on_event: EventHandler<ConnectionsAction>,
) -> Element {
    // The rows' handles, so the arrow keys move the keyboard and Escape can hand it back.
    let mut handles = use_signal(Vec::<Option<Rc<MountedData>>>::new);
    let count = rows.len();
    let reason = state.reason();
    let action = state.action();
    let open_name = match &detail {
        reyin_editor_core::screens::automation::connections_model::Detail::Closed => None,
        reyin_editor_core::screens::automation::connections_model::Detail::Loading(n)
        | reyin_editor_core::screens::automation::connections_model::Detail::Failed(n, _) => {
            Some(n.clone())
        }
        reyin_editor_core::screens::automation::connections_model::Detail::Shown(d) => {
            Some(d.id.clone())
        }
    };
    let open_index = open_name
        .as_ref()
        .and_then(|name| rows.iter().position(|v| &v.row.id == name));
    let open_row = open_index.map(|at| rows[at].clone());
    let show_list = count > 0 && state != ConnectionsState::Offline;
    let show_guide = matches!(
        state,
        ConnectionsState::Empty | ConnectionsState::List | ConnectionsState::ErrorReading(_)
    );
    let is_open = open_row.is_some();
    // Dynamic, so the wrapper has an id a test can find (a static one lives in the template).
    let two_id = "conn-two";
    rsx! {
        section { class: "conn-screen", "aria-label": "Connections",
            div { class: "hub-bar",
                h2 { class: "hub-title", "Connections" }
                if matches!(state, ConnectionsState::Empty | ConnectionsState::List) {
                    if let Some(action) = action {
                        button {
                            id: "conn-check",
                            class: "text-button",
                            r#type: "button",
                            onclick: move |_| on_event.call(ConnectionsAction::Reload),
                            "{action.label}"
                        }
                    }
                }
            }
            p { class: "screen-note conn-readonly", "{READ_ONLY_NOTE}" }
            match state {
                ConnectionsState::Loading => rsx! {
                    p { class: "screen-note", role: "status", "{reason}" }
                },
                ConnectionsState::Empty => rsx! {
                    p { class: "hub-empty", "{reason}" }
                },
                ConnectionsState::ErrorReading(_) | ConnectionsState::Offline => rsx! {
                    div { class: "hub-error", role: "alert",
                        p { "{reason}" }
                        if let Some(action) = action {
                            button {
                                class: "primary",
                                r#type: "button",
                                onclick: move |_| on_event.call(ConnectionsAction::Reload),
                                "{action.label}"
                            }
                        }
                    }
                },
                ConnectionsState::List => rsx! {},
            }
            if show_list {
                div {
                    id: "{two_id}",
                    class: "conn-two",
                    onkeydown: move |e| {
                        // Escape closes the detail and gives the keyboard back to its row.
                        if e.key() == Key::Escape && is_open {
                            e.prevent_default();
                            on_event.call(ConnectionsAction::Close);
                            if let Some(Some(target)) = open_index.and_then(|at| handles.peek().get(at).cloned()) {
                                spawn(async move {
                                    let _ = target.set_focus(true).await;
                                });
                            }
                        }
                    },
                    div { class: "conn-rows",
                        ul { class: "conn-items", "aria-label": "Connections",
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
                        if more && state == ConnectionsState::List {
                            button {
                                class: "text-button",
                                r#type: "button",
                                onclick: move |_| on_event.call(ConnectionsAction::MoreRows),
                                "Show more connections"
                            }
                        }
                    }
                    if is_open {
                        DetailPane { detail: detail.clone(), row: open_row, on_event }
                    }
                }
            }
            if show_guide {
                SetupGuideView {}
            }
        }
    }
}

// ---- the state-holding layer ------------------------------------------------------------------

/// The signals the screen's state lives in. `Copy`, so a spawned call can hold them.
#[derive(Clone, Copy)]
pub(crate) struct Sig {
    model: Signal<ConnectionsModel>,
    hooks: Signal<Option<HooksStatus>>,
    /// A read is in flight: another read is ignored (a double click reads once).
    reading: Signal<bool>,
}

impl Sig {
    /// New state; call it from a component (it makes signals).
    pub(crate) fn new() -> Self {
        Self {
            model: use_signal(ConnectionsModel::new),
            hooks: use_signal(|| None),
            reading: use_signal(|| false),
        }
    }
}

/// Read one page of connections (the first when `after` is `None`) and, for each new row, whether
/// it is quarantined (`connection.get`). A transport error stops the per-row reads.
async fn read_page(api: &Rc<dyn AutomationApi>, mut sig: Sig, after: Option<Cursor>) {
    match api
        .list_connections(PageRequest::control(CONNECTION_PAGE_ROWS), after)
        .await
    {
        Ok(page) => {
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
            let added = sig.model.write().apply_page(&page, views);
            for id in added {
                match api.connection_quarantined(&id).await {
                    Ok(state) => sig.model.write().set_quarantined(&id, state),
                    Err(e) if e.kind == ApiErrorKind::Transport => break,
                    Err(_) => {}
                }
            }
        }
        Err(error) => sig.model.write().fail(&error),
    }
}

/// The first read: the listener's queue counts (a failure leaves them unknown), then the list.
/// A connection that was open is read again after the list, so its pane and chip say what the
/// service says now (a secret may have been set since); if the list no longer has it, the detail
/// closes.
pub(crate) async fn read_all(api: Rc<dyn AutomationApi>, mut sig: Sig) {
    sig.reading.set(true);
    sig.model.write().begin_read(true);
    let reopen = sig.model.peek().open_name().cloned();
    let status = api.hooks_status().await.ok();
    *sig.hooks.write() = status;
    read_page(&api, sig, None).await;
    if let Some(id) = reopen {
        if sig.model.peek().row(&id).is_some() {
            let generation = sig.model.peek().generation();
            let result = api.connection_detail(&id).await;
            sig.model.write().apply_detail(&id, generation, result);
        } else {
            sig.model.write().close();
        }
    }
    sig.reading.set(false);
}

/// One thing the person did, as reads. [`ConnectionsAction::OpenFlows`] is the parent's: it
/// switches the tab.
pub(crate) async fn handle(api: Rc<dyn AutomationApi>, mut sig: Sig, what: ConnectionsAction) {
    match what {
        ConnectionsAction::Reload | ConnectionsAction::MoreRows if *sig.reading.peek() => {}
        ConnectionsAction::Reload => read_all(api, sig).await,
        ConnectionsAction::MoreRows => {
            let after = sig.model.peek().next().cloned();
            if after.is_some() {
                sig.reading.set(true);
                sig.model.write().begin_read(false);
                read_page(&api, sig, after).await;
                sig.reading.set(false);
            }
        }
        ConnectionsAction::Open(id) => {
            if !sig.model.write().open(&id) {
                return;
            }
            let generation = sig.model.peek().generation();
            let result = api.connection_detail(&id).await;
            sig.model.write().apply_detail(&id, generation, result);
        }
        ConnectionsAction::Close => sig.model.write().close(),
        ConnectionsAction::OpenFlows => {}
    }
}

/// The screen drawn from the state in `sig`.
pub(crate) fn connections_element(sig: Sig, on_event: EventHandler<ConnectionsAction>) -> Element {
    let snapshot = sig.model.read();
    rsx! {
        ConnectionsView {
            state: snapshot.state(),
            rows: snapshot.rows().to_vec(),
            more: snapshot.next().is_some(),
            detail: snapshot.detail().clone(),
            on_event,
        }
    }
}

/// The screen of the installed host: reads when it appears and turns each action into reads.
/// [`ConnectionsAction::OpenFlows`] goes to `on_open_flows`.
#[component]
pub(crate) fn ConnectionsPanel(
    #[props(default)] on_open_flows: Option<EventHandler<()>>,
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
    connections_element(
        sig,
        EventHandler::new(move |action| match (&action, on_open_flows) {
            (ConnectionsAction::OpenFlows, Some(open)) => open.call(()),
            (ConnectionsAction::OpenFlows, None) => {}
            _ => {
                spawn(handle(api.clone(), sig, action));
            }
        }),
    )
}
