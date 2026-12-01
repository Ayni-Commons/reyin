//! The Batch and Automations workspaces: empty, honest shells on the view-model of
//! `reyin_editor_core::screens`. Compiled only with the feature `native-api`; the web build has
//! no entry point to any of this (`entry_points` of the web capabilities is empty, MD-44).
//!
//! A shell shows the availability of its workspace (checking, ready, or the reason and the one
//! action of each unavailable state) and nothing else: when ready it is a plainly marked
//! container for the workspace. Every text from outside is a
//! [`DisplayText`](reyin_editor_core::screens::DisplayText) and is tested with the XSS corpus.
//!
//! One line per workspace: a module below and a stylesheet in [`CSS`].
//!
//! * `batch`: the shell, then the five steps (data, template, map, preview, run).
//! * `automation`: the shell, the hub, the flow builder, connections (read only), inbound
//!   endpoints (read only) and the import wizard.

// The batch and automation screens exist only in the native build (MD-44). The print queue
// list is drawn on both: the web build owns its queue through the contract too (D2, P4).
#[cfg(feature = "native-api")]
pub(crate) mod automation;
#[cfg(feature = "native-api")]
pub(crate) mod batch;
#[cfg(feature = "native-api")]
pub(crate) mod entry;
#[cfg(feature = "native-api")]
pub(crate) mod pack;
pub(crate) mod queue;
#[cfg(feature = "native-api")]
pub(crate) mod state;
#[cfg(feature = "native-api")]
pub(crate) mod status;

#[cfg(feature = "native-api")]
use crate::{Tab, app_toolbar};
#[cfg(feature = "native-api")]
use dioxus::prelude::*;

/// The workspace of the current tab, if it is one of the two (nothing otherwise).
#[cfg(feature = "native-api")]
pub(crate) fn native_screens(tab: Signal<Tab>, print_opened: Signal<bool>) -> Element {
    match tab() {
        Tab::Batch => rsx! {
            div { class: "screen",
                app_toolbar::ScreenToolbar { scope: "batch", tab, print_opened }
                batch::BatchScreen {}
            }
        },
        Tab::Automations => rsx! {
            div { class: "screen",
                app_toolbar::ScreenToolbar { scope: "automations", tab, print_opened }
                automation::AutomationScreen {}
            }
        },
        _ => rsx! {},
    }
}

/// The stylesheets of the screens, in order (tokens only; checked by `tests/stylesheet_lint.rs`,
/// which reads every file of `src/styles/`).
#[cfg(feature = "native-api")]
pub(crate) const CSS: &str = concat!(
    include_str!("../styles/screens.css"),
    include_str!("../styles/automation-hub.css"),
    include_str!("../styles/connections.css"),
    include_str!("../styles/inbound.css"),
    include_str!("../styles/history.css"),
    include_str!("../styles/answers.css"),
    include_str!("../styles/flow-builder.css"),
    include_str!("../styles/batch-data.css"),
    include_str!("../styles/batch-template.css"),
    include_str!("../styles/batch-map.css"),
    include_str!("../styles/batch-preview.css"),
    include_str!("../styles/batch-run.css"),
    include_str!("../styles/pack.css"),
    include_str!("../styles/queue.css"),
    include_str!("../styles/pack-key.css"),
    include_str!("../styles/pack-library.css"),
);

#[cfg(all(test, feature = "native-api"))]
mod acceptance_tests;
#[cfg(all(test, feature = "native-api"))]
mod tests;
