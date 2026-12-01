//! The list of connections: one row each with its name, kind, how many flows use it and
//! its chips. A row is a plain button that opens the connection; the arrow keys move between rows.

use dioxus::prelude::*;
use reyin_editor_core::screens::automation::connections_model::{
    ConnectionsAction, flows_line, row_chips,
};
use reyin_editor_core::screens::automation::model::ConnectionView;
use std::rc::Rc;

/// One row.
#[component]
pub(crate) fn ConnectionItem(
    view: ConnectionView,
    index: usize,
    open: bool,
    on_event: EventHandler<ConnectionsAction>,
    on_mounted: EventHandler<(usize, Rc<MountedData>)>,
    on_arrow: EventHandler<(usize, String)>,
) -> Element {
    let chips = row_chips(&view);
    let flows = flows_line(view.row.flows);
    // A missing secret is said once, by its chip.
    let secret = view.row.secret_present.then_some("Secret present");
    let position = index + 1;
    let label = format!("Open connection {} (row {position})", view.row.name);
    let (click_id, key_id) = (view.row.id.clone(), view.row.id.clone());
    let button_id = format!("conn-row-{index}");
    let item_class = if open {
        "conn-item is-open"
    } else {
        "conn-item"
    };
    let current = if open { "true" } else { "false" };
    rsx! {
        li { class: "{item_class}",
            button {
                id: "{button_id}",
                class: "conn-row",
                r#type: "button",
                "aria-label": "{label}",
                "aria-current": "{current}",
                onmounted: move |e| on_mounted.call((index, e.data())),
                onclick: move |_| on_event.call(ConnectionsAction::Open(click_id.clone())),
                onkeydown: move |e| {
                    if e.key() == Key::Enter || e.key() == Key::Character(" ".to_owned()) {
                        // The button's own activation does the same; opening is idempotent.
                        e.prevent_default();
                        on_event.call(ConnectionsAction::Open(key_id.clone()));
                        return;
                    }
                    let key = e.key().to_string();
                    if matches!(key.as_str(), "ArrowDown" | "ArrowUp" | "Home" | "End") {
                        e.prevent_default();
                        on_arrow.call((index, key));
                    }
                },
                span { class: "screen-text conn-name", "{view.row.name}" }
                span { class: "screen-note", "{view.row.preset}" }
            }
            span { class: "screen-note", "{flows}" }
            if let Some(secret) = secret {
                span { class: "screen-note", "{secret}" }
            }
            for chip in chips {
                span { class: "chip chip-{chip.tone}", "{chip.label}" }
            }
        }
    }
}
