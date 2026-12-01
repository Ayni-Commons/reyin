//! Inspector tabs: role=tablist/tab/tabpanel,
//! aria-selected, aria-controls, Left/Right/Home/End, and only the active tab in
//! the tab order. The Inspector and the library module own the pane content; this module owns the
//! strip and the mount points.

use dioxus::prelude::*;

/// The DOM id of a tab button.
pub(crate) fn tab_dom_id(tabs_id: &str, tab_id: &str) -> String {
    format!("{tabs_id}-tab-{tab_id}")
}

/// The DOM id of the pane a tab controls.
pub(crate) fn panel_dom_id(tabs_id: &str, tab_id: &str) -> String {
    format!("{tabs_id}-panel-{tab_id}")
}

/// The index a keyboard event moves to, wrapping at the ends. Home and End jump.
/// Returns None when the key is not a tab key or there is nothing to move to.
pub(crate) fn step_index(len: usize, current: usize, key: &str) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let current = current.min(len - 1);
    match key {
        "ArrowRight" => Some((current + 1) % len),
        "ArrowLeft" => Some((current + len - 1) % len),
        "Home" => Some(0),
        "End" => Some(len - 1),
        _ => None,
    }
}

fn focus_tab(tabs_id: &str, tab_id: &str) {
    let id = tab_dom_id(tabs_id, tab_id);
    let _ = document::eval(&format!("document.getElementById('{id}')?.focus()"));
}

/// A tab strip. tabs is (id, label) in display order; active is the selected id.
#[component]
pub(crate) fn Tabs(
    id: &'static str,
    #[props(default)] label: String,
    tabs: Vec<(&'static str, &'static str)>,
    active: String,
    on_select: EventHandler<&'static str>,
) -> Element {
    // Precompute every id so the rsx carries plain identifiers (the same helper
    // is used by TabPanel, so aria-controls and the pane id can never drift).
    let rows: Vec<(usize, &'static str, &'static str, String, String)> = tabs
        .iter()
        .enumerate()
        .map(|(i, (tab_id, tab_label))| {
            (
                i,
                *tab_id,
                *tab_label,
                tab_dom_id(id, tab_id),
                panel_dom_id(id, tab_id),
            )
        })
        .collect();
    // One key handler per tab: move selection and DOM focus together.
    let items = rows.clone();
    let active_for_keys = active.clone();
    let make_key = move |index: usize| {
        let items = items.clone();
        let active = active_for_keys.clone();
        move |e: KeyboardEvent| {
            let current = items
                .iter()
                .position(|(_, tab_id, _, _, _)| *tab_id == active)
                .unwrap_or(index);
            let Some(next) = step_index(items.len(), current, &e.key().to_string()) else {
                return;
            };
            e.prevent_default();
            let next_id = items[next].1;
            on_select.call(next_id);
            focus_tab(id, next_id);
        }
    };
    rsx! {
        div { class: "tabs", role: "tablist", "aria-label": "{label}",
            for (index, tab_id, tab_label, dom_id, panel_id) in rows {
                button {
                    key: "{tab_id}",
                    id: "{dom_id}",
                    class: if active == tab_id { "tab-button active" } else { "tab-button" },
                    r#type: "button",
                    role: "tab",
                    "aria-selected": "{active == tab_id}",
                    "aria-controls": "{panel_id}",
                    tabindex: if active == tab_id { "0" } else { "-1" },
                    onclick: move |_| on_select.call(tab_id),
                    onkeydown: make_key(index),
                    "{tab_label}"
                }
            }
        }
    }
}

/// The pane controlled by a tab; hidden content is removed from the
/// accessibility tree, so a closed pane cannot be tabbed into.
#[component]
pub(crate) fn TabPanel(
    tabs_id: &'static str,
    tab_id: &'static str,
    active: String,
    #[props(default)] class: &'static str,
    children: Element,
) -> Element {
    let visible = active == tab_id;
    let dom_id = panel_dom_id(tabs_id, tab_id);
    let tab_dom = tab_dom_id(tabs_id, tab_id);
    rsx! {
        div {
            id: "{dom_id}",
            class: "tab-pane {class}",
            role: "tabpanel",
            "aria-labelledby": "{tab_dom}",
            hidden: !visible,
            tabindex: "0",
            {children}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arrow_home_and_end_move_and_wrap() {
        assert_eq!(step_index(3, 0, "ArrowRight"), Some(1));
        assert_eq!(step_index(3, 2, "ArrowRight"), Some(0), "wraps");
        assert_eq!(step_index(3, 0, "ArrowLeft"), Some(2), "wraps");
        assert_eq!(step_index(3, 1, "Home"), Some(0));
        assert_eq!(step_index(3, 1, "End"), Some(2));
        assert_eq!(step_index(3, 1, "Enter"), None);
        assert_eq!(step_index(0, 0, "ArrowRight"), None);
        assert_eq!(step_index(1, 0, "ArrowRight"), Some(0));
    }

    #[test]
    fn tab_and_pane_ids_stay_linked() {
        assert_eq!(
            tab_dom_id("inspector", "properties"),
            "inspector-tab-properties"
        );
        assert_eq!(
            panel_dom_id("inspector", "properties"),
            "inspector-panel-properties"
        );
    }

    #[test]
    fn the_strip_and_panes_mount() {
        fn app() -> Element {
            let mut active = use_signal(|| "properties".to_string());
            rsx! {
                Tabs {
                    id: "inspector",
                    label: "Inspector",
                    tabs: vec![("properties", "Properties"), ("layers", "Layers"), ("data", "Data")],
                    active: active(),
                    on_select: move |id: &'static str| active.set(id.to_string()),
                }
                TabPanel { tabs_id: "inspector", tab_id: "properties", active: active(), p { "Properties pane" } }
                TabPanel { tabs_id: "inspector", tab_id: "layers", active: active(), p { "Layers pane" } }
                TabPanel { tabs_id: "inspector", tab_id: "data", active: active(), p { "Data pane" } }
            }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
    }
}
