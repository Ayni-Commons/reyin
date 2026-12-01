//! The entry point that lives inside another screen: the variables panel's "Use with data" (mockup
//! P-30). It asks `entry_points` of the current capabilities, so a build or state that does not
//! offer the entry draws nothing.
//!
//! The toolbar's Print button used to carry a one-item drop-down ("Batch print from data") beside
//! it. It was removed: Print is a plain button, and Batch job stays
//! reachable from File > Batch print from data, the Welcome card, Printers > Print from a data
//! file, a dropped data file and "Use with data" here.

use crate::screens::state;
use dioxus::prelude::*;
use reyin_editor_core::screens::{EntryKind, EntryPoint, Surface, entry_points};

/// The entry of `kind` for the current capabilities, if offered.
fn offered(kind: EntryKind) -> Option<EntryPoint> {
    entry_points(&crate::capabilities())
        .into_iter()
        .find(|e| e.kind == kind)
}

/// "Use with data" under the variables of the open label.
#[component]
pub(crate) fn UseWithData() -> Element {
    let Some(entry) = offered(EntryKind::VariablesPanel) else {
        return rsx! {};
    };
    rsx! {
        button {
            class: "use-with-data",
            r#type: "button",
            onclick: move |_| state::open(Surface::Batch),
            "{entry.label}"
        }
        p { class: "hint", "Opens Batch job." }
    }
}
