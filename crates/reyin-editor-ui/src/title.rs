//! The window and browser-tab title: the label's name and whether it has
//! unsaved edits (audit UI-15). Until the app has loaded the page shows the
//! app name alone, the fixed title of `index.html`.

use crate::file_bar::is_unsaved;
use dioxus::prelude::*;
use reyin_editor_core::Editor;

/// What an unnamed label is called in the title.
const UNNAMED: &str = "Untitled label";

/// "Name - Reyin", with a leading dot while the label has unsaved edits.
pub(crate) fn window_title(name: &str, unsaved: bool) -> String {
    let name = name.trim();
    let shown = if name.is_empty() { UNNAMED } else { name };
    let dot = if unsaved { "\u{2022} " } else { "" };
    format!("{dot}{shown} - Reyin")
}

/// Keep the browser tab and the desktop window titled with the open label.
pub(crate) fn use_window_title(editor: Signal<Editor>) {
    // The memo only changes when the name or the unsaved state does, so the
    // page and window are touched on those changes, not on every drag.
    let title = use_memo(move || {
        let ed = editor.read();
        window_title(&ed.document().name, is_unsaved(&ed))
    });
    use_effect(move || apply(&title.read()));
}

fn apply(title: &str) {
    // A JSON string is a valid JavaScript string literal.
    if let Ok(literal) = serde_json::to_string(title) {
        let _ = document::eval(&format!("document.title = {literal}"));
    }
    #[cfg(feature = "desktop")]
    dioxus::desktop::window().set_title(title);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_named_saved_label_shows_its_name() {
        assert_eq!(window_title("Shelf 4", false), "Shelf 4 - Reyin");
    }

    #[test]
    fn unsaved_edits_add_a_dot() {
        assert_eq!(window_title("Shelf 4", true), "\u{2022} Shelf 4 - Reyin");
    }

    #[test]
    fn an_unnamed_label_has_a_readable_title() {
        assert_eq!(window_title("", false), "Untitled label - Reyin");
        assert_eq!(window_title("   ", true), "\u{2022} Untitled label - Reyin");
    }

    /// What the build tool (dx 0.7) does with the page: its configured title
    /// replaces every `{app_title}`; a page without one gets the title added
    /// before the first `</title`. No configuration is committed, so the title
    /// it writes is the framework's default.
    fn built_page(html: &str, configured_title: &str) -> String {
        if html.contains("{app_title}") {
            html.replace("{app_title}", configured_title)
        } else if let Some(at) = html.find("</title") {
            let mut built = html.to_string();
            built.insert_str(at, configured_title);
            built
        } else {
            html.to_string()
        }
    }

    /// Until the app has loaded, the tab reads "Reyin" whatever title the build
    /// tool is configured with: the page keeps the tool's placeholder, but in a
    /// comment, so the tool has nothing to add to the title element.
    #[test]
    fn the_page_title_before_the_app_loads_is_the_app_name() {
        let html = include_str!("../index.html");
        assert_eq!(html.matches("<title>").count(), 1);
        assert_eq!(html.matches("{app_title}").count(), 1);
        let (before, after) = html.split_once("{app_title}").expect("placeholder");
        assert!(
            before.rfind("<!--") > before.rfind("-->") && after.trim_start().starts_with("-->"),
            "the placeholder is not at the end of a comment"
        );
        for configured in ["dioxus | \u{26fa}", "Reyin", ""] {
            let built = built_page(html, configured);
            assert_eq!(built.matches("<title>Reyin</title>").count(), 1);
            assert_eq!(built.matches("<title>").count(), 1);
        }
        // Without the placeholder the default title lands in the title element.
        let bare = "<head><title>Reyin</title></head>";
        assert!(built_page(bare, "dioxus").contains("<title>Reyindioxus</title>"));
        // The loaded app's title ends with the same name.
        assert!(window_title("Shelf 4", false).ends_with(" - Reyin"));
    }
}
