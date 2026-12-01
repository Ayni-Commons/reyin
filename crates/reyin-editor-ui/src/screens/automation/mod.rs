//! The Automations workspace (the shell and the hub). When the daemon answers and offers flows
//! the workspace shows its tabs ([`tabs`]; only the built ones) and the hub ([`hub`]); the other
//! modules add the builder, connections, endpoints, history, the confirmation inbox and the import
//! review. Every other state shows its reason
//! and its one action. [`AutomationView`] is the props view and [`AutomationScreen`] gives it the tabs.

pub(crate) mod answer;
pub(crate) mod builder;
pub(crate) mod connections;
pub(crate) mod history;
pub(crate) mod hub;
pub(crate) mod import;
pub(crate) mod inbound;
pub(crate) mod inbox;
pub(crate) mod tabs;

#[cfg(test)]
mod tests;

use crate::screens::state;
use crate::screens::status::AvailabilityPanel;
use dioxus::prelude::*;
use reyin_editor_core::screens::{ActionKind, Availability};

/// What the shell draws: the reason and one action while the workspace is not available, else the
/// `body` (the tabs) under the title.
#[component]
pub(crate) fn AutomationView(
    availability: Availability,
    on_action: EventHandler<ActionKind>,
    body: Element,
) -> Element {
    if !availability.is_ready() {
        return rsx! {
            AvailabilityPanel { heading: "Automations", availability, on_action }
        };
    }
    rsx! {
        section { class: "screen-body", "aria-label": "Automations",
            h1 { class: "screen-title", "Automations" }
            {body}
        }
    }
}

/// The Automations workspace, reading the shared state.
#[component]
pub(crate) fn AutomationScreen() -> Element {
    rsx! {
        AutomationView {
            availability: state::CAPS().automation,
            body: rsx! {
                tabs::AutomationTabs {}
            },
            on_action: move |kind| {
                if kind == ActionKind::CheckAgain {
                    state::recheck();
                }
            },
        }
    }
}
