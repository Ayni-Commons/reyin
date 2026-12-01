//! S-21 empty canvas: the first-run/no-elements start with Add text and
//! Browse library. Mounted over the canvas when the label has no elements.

use dioxus::prelude::*;
use reyin_editor_core::Editor;

/// The no-elements start. Add text adds a real text element and selects it;
/// Browse library opens the existing preset browser.
#[component]
pub(crate) fn EmptyCanvas(
    mut editor: Signal<Editor>,
    mut selected: Signal<Option<usize>>,
    // Hands the user to Presets and opens the preset browser there (the
    // browser is mounted on the Presets surface, not on Design).
    on_browse: EventHandler<()>,
) -> Element {
    rsx! {
        div { class: "canvas-empty",
            crate::ui::empty::EmptyState {
                heading: "Your next label starts here.",
                body: "Add text or a QR code, or browse the templates.",
                primary_label: "Add text",
                primary: move |_| {
                    let index = crate::palette::add(&mut editor.write(), crate::palette::Kind::Text);
                    if let Some(index) = index {
                        selected.set(Some(index));
                    }
                },
                secondary_label: "Browse templates",
                secondary: move |_| on_browse.call(()),
            }
        }
    }
}
