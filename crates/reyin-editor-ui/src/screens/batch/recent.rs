//! The list of recent batches: the batches that have not finished and those this session
//! finished, at most ten, each with the action that fits it (Resume, Retry failed rows, Open).
//!
//! The File menu has one entry, "Recent batches", that is switched on when this list is not empty
//! and opens it here. The titles are not put into the menu itself: an operating-system menu reads
//! `&` as a mnemonic marker and takes no markup, and a title is a file name from outside. Every
//! title is a `DisplayText`, cleaned again by `recent_batches` (no mnemonic marker, at most 60
//! characters).

use dioxus::prelude::*;
use reyin_editor_core::screens::RecentBatch;
use reyin_editor_core::screens::batch::run_step::BatchRef;

/// What the person did in the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RecentEvent {
    /// Open a batch; with `retry` its failed rows are put back at once.
    Open(BatchRef, bool),
    /// Close the list.
    Close,
}

/// The id of the list's root.
pub(crate) const ROOT_ID: &str = "rc-root";

/// The recent batches.
#[component]
pub(crate) fn RecentPanel(
    items: Vec<RecentBatch>,
    #[props(default = false)] more: bool,
    on_event: EventHandler<RecentEvent>,
) -> Element {
    rsx! {
        section { id: "{ROOT_ID}", class: "batch-step rc-panel", "aria-label": "Recent batches",
            h2 { class: "batch-step-title", "Recent batches" }
            if items.is_empty() {
                p { class: "batch-muted", id: "rc-none", "No recent batches yet." }
            }
            if more {
                p { class: "batch-muted", id: "rc-more", "There are more batches than are listed here. Only the newest are shown." }
            }
            ul { class: "rc-list",
                for (i, item) in items.iter().cloned().enumerate() {
                    li { key: "{i}", class: "rc-item",
                        span { class: "rc-title", "{item.title}" }
                        span { class: "batch-muted", "{item.phase_word()}" }
                        button {
                            class: "btn",
                            id: "rc-open-{i}",
                            r#type: "button",
                            onclick: {
                                let retry = item.action() == "Retry failed rows";
                                let batch = item.batch;
                                move |_| on_event.call(RecentEvent::Open(batch, retry))
                            },
                            "{item.action()}"
                        }
                    }
                }
            }
            div { class: "batch-foot",
                button { class: "btn", id: "rc-close", r#type: "button", onclick: move |_| on_event.call(RecentEvent::Close), "Close" }
            }
        }
    }
}
