//! The Batch workspace (the shell and steps 1 and 2): "Batch job", opened from the File
//! menu, the Welcome card, the Printers menu, the toolbar, a dropped data file and the variables
//! panel.
//!
//! When ready it shows the five-step stepper and the screen of the current step: step 1 picks a
//! data file in the native dialog and shows how it was read, step 2 ranks the templates against it
//! ([`data_step`], [`template_step`], driven by [`stepper`]), step 3 matches the columns to the
//! variables ([`map_step`]), step 4 checks the labels ([`preview_step`]), step 5 prints and watches ([`run_step`]). Every text from a file or the library is a
//! [`DisplayText`](reyin_editor_core::screens::DisplayText) and is tested with the XSS corpus.

pub(crate) mod data_step;
pub(crate) mod map_step;
pub(crate) mod preview_step;
pub(crate) mod recent;
pub(crate) mod run_step;
pub(crate) mod stepper;
pub(crate) mod template_step;

#[cfg(test)]
mod tests;

use crate::screens::state::{self, DroppedFile};
use crate::screens::status::AvailabilityPanel;
use dioxus::prelude::*;
use reyin_editor_core::screens::{ActionKind, Availability};

/// The id of the heading of the current step (an interpolated constant: the keyboard test finds it
/// by its id). Only one step is on screen at a time.
pub(crate) const HEADING_ID: &str = "batch-step-heading";

/// The heading of a step or a state. When it appears (a step changed, a read ended) it takes focus,
/// so a keyboard or screen reader person lands on the new screen instead of the top of the window
/// after the button they pressed went away. A heading that must not take focus (the reading state,
/// where Cancel does) says so.
#[component]
pub(crate) fn FocusHeading(title: &'static str, #[props(default = true)] focus: bool) -> Element {
    rsx! {
        h2 {
            id: "{HEADING_ID}",
            class: "batch-step-title",
            tabindex: "-1",
            onmounted: move |e| {
                if focus {
                    let heading = e.data();
                    spawn(async move {
                        let _ = heading.set_focus(true).await;
                    });
                }
            },
            "{title}"
        }
    }
}

/// What the shell draws.
#[component]
pub(crate) fn BatchView(
    availability: Availability,
    dropped: Option<DroppedFile>,
    on_action: EventHandler<ActionKind>,
) -> Element {
    if !availability.is_ready() {
        return rsx! {
            AvailabilityPanel { heading: "Batch job", availability, on_action }
        };
    }
    rsx! {
        section { class: "screen-body", "aria-label": "Batch job",
            h1 { class: "screen-title", "Batch job" }
            stepper::BatchWorkspace { dropped }
        }
    }
}

/// The Batch workspace, reading the shared state. When it is ready it offers its two entries: a
/// batch from a file (one label for every row) and a label pack (several labels for one job). The batch entry is the one that was always there.
#[component]
pub(crate) fn BatchScreen() -> Element {
    let mut pack_mode = use_signal(|| false);
    let ready = state::CAPS().batch.is_ready();
    rsx! {
        if ready {
            div { class: "batch-modes", role: "group", "aria-label": "What to print",
                button {
                    class: if pack_mode() { "secondary" } else { "primary" },
                    r#type: "button",
                    "aria-pressed": "{!pack_mode()}",
                    onclick: move |_| pack_mode.set(false),
                    "Batch from a file"
                }
                button {
                    class: if pack_mode() { "primary" } else { "secondary" },
                    r#type: "button",
                    "aria-pressed": "{pack_mode()}",
                    onclick: move |_| pack_mode.set(true),
                    "Label pack"
                }
            }
        }
        if ready && pack_mode() {
            section { class: "screen-body", "aria-label": "Label pack",
                h1 { class: "screen-title", "Label pack" }
                crate::screens::pack::workspace::PackWorkspace {}
            }
        } else {
            BatchView {
                availability: state::CAPS().batch,
                dropped: state::DROPPED(),
                on_action: move |kind| {
                    if kind == ActionKind::CheckAgain {
                        state::recheck();
                    }
                },
            }
        }
    }
}
