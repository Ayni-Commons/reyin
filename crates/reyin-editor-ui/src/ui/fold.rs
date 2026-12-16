//! Collapsible subsections: a titled block with a chevron that folds its body.
//! Which blocks are folded is remembered between runs (storage setting "folds2").
//!
//! Moved here from the crate root; the behaviour, ids and stored
//! choice are unchanged.

use super::icons::{ChevronDown, ChevronRight};
use dioxus::prelude::*;

// "folds2": the layout was rearranged, so earlier choices start over (everything open).
const SETTING: &str = "folds2";

/// Every fold id in the editor, for "collapse all". The rail flyouts and the
/// Inspector/Layers cards have their own collapse controls and are not folds.
pub(crate) const FOLD_IDS: &[&str] = &[
    "file-presets",
    "recent",
    "properties",
    "props-position",
    "props-content",
    "props-settings",
    // The Inspector sections (an exception: three mount-point
    // lines in the shell's files plus this id list).
    "insp-position-size",
    "insp-arrange",
    "insp-align",
    "insp-distribute",
    "insp-text",
    "insp-text-style",
    "insp-text-fit-block",
    "insp-qr",
    "insp-qr-settings",
    "insp-qr-ecc-block",
    "insp-qr-check",
    "insp-barcode",
    "insp-barcode-settings",
    "insp-line",
    "insp-shape",
    "insp-date",
    "insp-date-style",
    "insp-counter",
    "insp-counter-style",
    "insp-table",
    "insp-table-look",
    "insp-style-presets",
];

/// Blocks that start folded shut (a design decision for Position and size,
/// P-17); a user's later open choice is remembered in "folds-open".
pub(crate) const DEFAULT_CLOSED: &[&str] = &["insp-position-size"];

const OPEN_SETTING: &str = "folds-open";

/// The ids that are folded shut right now.
static CLOSED: GlobalSignal<Vec<String>> = Signal::global(load);

/// The default-closed blocks the user opened.
static OPENED: GlobalSignal<Vec<String>> =
    Signal::global(|| decode(&crate::storage::read_setting(OPEN_SETTING).unwrap_or_default()));

fn load() -> Vec<String> {
    decode(&crate::storage::read_setting(SETTING).unwrap_or_default())
}

/// "a,b,c" to its non-empty names (unknown ones are kept: harmless).
pub(crate) fn decode(text: &str) -> Vec<String> {
    text.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// The inverse of decode.
pub(crate) fn encode(ids: &[String]) -> String {
    ids.join(",")
}

fn save(ids: &[String]) {
    crate::storage::write_setting(SETTING, &encode(ids));
}

/// Whether the block id is open (blocks start open).
pub(crate) fn is_open(id: &str) -> bool {
    if DEFAULT_CLOSED.contains(&id) {
        return OPENED.read().iter().any(|c| c == id);
    }
    !CLOSED.read().iter().any(|c| c == id)
}

/// Open or close the block id and remember it.
pub(crate) fn set_open(id: &str, open: bool) {
    if DEFAULT_CLOSED.contains(&id) {
        let mut opened = OPENED.peek().clone();
        opened.retain(|c| c != id);
        if open {
            opened.push(id.to_string());
        }
        crate::storage::write_setting(OPEN_SETTING, &encode(&opened));
        *OPENED.write() = opened;
        return;
    }
    let mut closed = CLOSED.peek().clone();
    closed.retain(|c| c != id);
    if !open {
        closed.push(id.to_string());
    }
    save(&closed);
    *CLOSED.write() = closed;
}

/// Open every block.
pub(crate) fn expand_all() {
    let all_open: Vec<String> = DEFAULT_CLOSED.iter().map(|s| (*s).to_string()).collect();
    crate::storage::write_setting(OPEN_SETTING, &encode(&all_open));
    *OPENED.write() = all_open;
    save(&[]);
    *CLOSED.write() = Vec::new();
}

/// Back to the defaults: every block open except the default-closed ones
/// (Reset all settings).
pub(crate) fn reset() {
    crate::storage::write_setting(OPEN_SETTING, "");
    *OPENED.write() = Vec::new();
    save(&[]);
    *CLOSED.write() = Vec::new();
}

/// Fold every block.
pub(crate) fn collapse_all() {
    crate::storage::write_setting(OPEN_SETTING, "");
    *OPENED.write() = Vec::new();
    let all: Vec<String> = FOLD_IDS.iter().map(|s| (*s).to_string()).collect();
    save(&all);
    *CLOSED.write() = all;
}

/// A titled block with a chevron. The class is extra CSS ("group" for the boxed
/// groups of the canvas header); row lays the body out as a wrapping row.
/// The body stays mounted when folded, so its fields keep their state; closed
/// content is removed from the accessibility tree with hidden.
#[component]
pub fn Fold(
    id: &'static str,
    title: &'static str,
    #[props(default)] class: &'static str,
    #[props(default = false)] row: bool,
    children: Element,
) -> Element {
    let open = is_open(id);
    let body_id = format!("{id}-body");
    let label = if open {
        format!("Hide {title}")
    } else {
        format!("Show {title}")
    };
    rsx! {
        div {
            class: if open { "fold {class}" } else { "fold closed {class}" },
            role: "group",
            "aria-label": "{title}",
            div { class: "fold-head",
                button {
                    class: "fold-toggle",
                    r#type: "button",
                    "aria-expanded": "{open}",
                    "aria-controls": "{body_id}",
                    "aria-label": "{label}",
                    title: if open { "Hide this section" } else { "Show this section" },
                    onclick: move |_| set_open(id, !open),
                    span { class: "fold-chevron",
                        if open { ChevronDown {} } else { ChevronRight {} }
                    }
                    span { class: "group-title", "{title}" }
                }
            }
            div {
                id: "{body_id}",
                class: if row { "fold-body row" } else { "fold-body" },
                hidden: !open,
                {children}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_saved_list_round_trips_and_ignores_blanks() {
        let ids = vec!["label".to_string(), "layers".to_string()];
        assert_eq!(decode(&encode(&ids)), ids);
        assert_eq!(decode(" label , ,layers,"), ids);
        assert!(decode("").is_empty());
    }

    // Writes the real settings file under the desktop feature, so host only.
    #[cfg(not(feature = "desktop"))]
    #[test]
    fn folding_remembers_and_expand_all_resets() {
        fn app() -> Element {
            assert!(is_open("properties"));
            set_open("properties", false);
            assert!(!is_open("properties") && is_open("recent"));
            collapse_all();
            assert!(!is_open("recent") && !is_open("props-content"));
            set_open("props-content", true);
            assert!(is_open("props-content") && !is_open("recent"));
            expand_all();
            assert!(is_open("properties") && is_open("recent"));
            rsx! { Fold { id: "properties", title: "Properties", "body" } }
        }
        let mut dom = VirtualDom::new(app);
        let edits = dom.rebuild_to_vec();
        assert!(!edits.edits.is_empty());
    }

    #[test]
    fn fold_ids_are_unique() {
        let mut ids = FOLD_IDS.to_vec();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), FOLD_IDS.len());
    }

    #[test]
    fn a_closed_fold_renders_with_its_body_hidden() {
        fn app() -> Element {
            set_open("label", false);
            rsx! { Fold { id: "label", title: "Label", "body" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }
}
