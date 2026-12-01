//! Menu and context-menu primitive: role=menu and
//! role=menuitem, a shortcut hint, separators, disabled items with a reason, one
//! menu at a time and Up/Down/Home/End roving focus. The menu data of the app
//! menu bar is built in menu_bar.rs; this module only draws a list.

use dioxus::prelude::*;

/// One selectable row of a menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MenuEntry {
    pub(crate) label: &'static str,
    /// The shortcut hint shown at the right in mono.
    pub(crate) hint: &'static str,
    /// Why the item is disabled; also its tooltip. Empty when enabled.
    pub(crate) reason: &'static str,
    pub(crate) disabled: bool,
    /// A ticked item (the current zoom or scale, toggles).
    pub(crate) checked: bool,
}

impl MenuEntry {
    /// An enabled command row.
    pub(crate) fn command(label: &'static str, hint: &'static str) -> Self {
        Self {
            label,
            hint,
            reason: "",
            disabled: false,
            checked: false,
        }
    }

    /// A greyed row that says how to enable it.
    pub(crate) fn blocked(label: &'static str, reason: &'static str) -> Self {
        Self {
            label,
            hint: "",
            reason,
            disabled: true,
            checked: false,
        }
    }

    /// A checked (current) row.
    pub(crate) fn checked(label: &'static str, hint: &'static str) -> Self {
        Self {
            label,
            hint,
            reason: "",
            disabled: false,
            checked: true,
        }
    }
}

/// A menu is a sequence of entries and separators.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MenuRow {
    Entry(MenuEntry),
    Separator,
}

impl MenuEntry {
    /// Whether keyboard focus can rest on the row. A greyed row that explains how
    /// to enable it stays reachable, so its tooltip opens on focus as well as hover.
    fn focusable(&self) -> bool {
        !self.disabled || !self.reason.is_empty()
    }
}

/// The row a keyboard event moves focus to, skipping separators and greyed rows
/// that give no reason, and wrapping at the ends. Home/End jump to the first/last.
pub(crate) fn next_row(rows: &[MenuRow], from: usize, key: &str) -> Option<usize> {
    let enabled: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, row)| matches!(row, MenuRow::Entry(entry) if entry.focusable()))
        .map(|(i, _)| i)
        .collect();
    let first = *enabled.first()?;
    let last = *enabled.last()?;
    let pos = enabled.iter().position(|i| *i == from).unwrap_or(0);
    Some(match key {
        "ArrowDown" => enabled[(pos + 1) % enabled.len()],
        "ArrowUp" => enabled[(pos + enabled.len() - 1) % enabled.len()],
        "Home" => first,
        "End" => last,
        _ => return None,
    })
}

fn focus_item(menu_id: &str, row: usize) {
    let _ = document::eval(&format!(
        "document.getElementById('{menu_id}-item-{row}')?.focus()"
    ));
}

/// The menu list. on_pick receives the row index into rows; on_close is called
/// on Escape so the owner can drop its open state.
#[component]
pub(crate) fn MenuList(
    id: &'static str,
    #[props(default)] label: String,
    rows: Vec<MenuRow>,
    on_pick: EventHandler<usize>,
    #[props(default)] on_close: Option<EventHandler<()>>,
) -> Element {
    let mut focused = use_signal(|| {
        rows.iter()
            .position(|row| matches!(row, MenuRow::Entry(entry) if !entry.disabled))
            .or_else(|| {
                rows.iter()
                    .position(|row| matches!(row, MenuRow::Entry(entry) if entry.focusable()))
            })
            .unwrap_or(0)
    });
    use_effect({
        let rows = rows.clone();
        move || {
            // Focus the first enabled item when the menu opens.
            if let Some(first) = rows
                .iter()
                .position(|row| matches!(row, MenuRow::Entry(entry) if !entry.disabled))
                .or_else(|| {
                    rows.iter()
                        .position(|row| matches!(row, MenuRow::Entry(entry) if entry.focusable()))
                })
            {
                focused.set(first);
                focus_item(id, first);
            }
        }
    });
    let items = rows.clone();
    let make_key = move |index: usize| {
        let items = items.clone();
        move |e: KeyboardEvent| {
            if e.key() == Key::Escape {
                if let Some(on_close) = on_close {
                    e.prevent_default();
                    e.stop_propagation();
                    on_close.call(());
                }
                return;
            }
            let Some(next) = next_row(&items, index, &e.key().to_string()) else {
                return;
            };
            e.prevent_default();
            focused.set(next);
            focus_item(id, next);
        }
    };
    let rendered = rows
        .iter()
        .enumerate()
        .map(|(index, row)| (index, *row))
        .collect::<Vec<_>>();
    rsx! {
        div { class: "menu-list", role: "menu", "aria-label": "{label}",
            for (index, row) in rendered {
                match row {
                    MenuRow::Separator => rsx! { hr { key: "sep-{index}" } },
                    MenuRow::Entry(entry) => {
                        let dom_id = format!("{id}-item-{index}");
                        let reason_id = format!("{id}-reason-{index}");
                        let class = if entry.checked { "menu-item checked" } else { "menu-item" };
                        rsx! {
                            button {
                                key: "item-{index}",
                                id: "{dom_id}",
                                class: "{class}",
                                r#type: "button",
                                role: "menuitem",
                                // Never the `disabled` attribute: it would drop the row from
                                // the tab order and hide its reason from keyboard users.
                                "aria-describedby": if entry.reason.is_empty() { None } else { Some(reason_id.clone()) },
                                tabindex: if focused() == index { "0" } else { "-1" },
                                "aria-disabled": "{entry.disabled}",
                                // Keep keyboard focus where it is while clicking.
                                onmousedown: move |e| e.prevent_default(),
                                onfocus: move |_| focused.set(index),
                                onkeydown: make_key(index),
                                onclick: move |_| if !entry.disabled { on_pick.call(index) },
                                // The whole label, only for one that can be cut short
                                // (a title on every label would be read out twice).
                                span { class: "menu-label", title: label_title(entry.label),
                                    if entry.checked { "✓ " }
                                    "{entry.label}"
                                }
                                span { class: "menu-hint", "{entry.hint}" }
                                if !entry.reason.is_empty() {
                                    span { id: "{reason_id}", class: "menu-reason", role: "tooltip", "aria-hidden": "true", "{entry.reason}" }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

/// The longest label a menu shows whole (`.menu-label` in shell.css: 48ch).
const LABEL_LIMIT: usize = 48;

/// The title of a label: its full text when it is long enough to be cut.
fn label_title(label: &str) -> Option<String> {
    (label.chars().count() > LABEL_LIMIT).then(|| label.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows() -> Vec<MenuRow> {
        vec![
            MenuRow::Entry(MenuEntry::command("Undo", "Cmd/Ctrl+Z")),
            MenuRow::Entry(MenuEntry::command("Redo", "Shift+Cmd/Ctrl+Z")),
            MenuRow::Separator,
            MenuRow::Entry(MenuEntry::blocked(
                "Image",
                "Pictures need file loading, which is not built yet.",
            )),
            MenuRow::Entry(MenuEntry::checked("Zoom: 100%", "")),
        ]
    }

    #[test]
    fn keyboard_navigation_skips_separators_and_disabled_items() {
        let rows = rows();
        assert_eq!(next_row(&rows, 0, "ArrowDown"), Some(1));
        assert_eq!(
            next_row(&rows, 1, "ArrowDown"),
            Some(3),
            "separator skipped; the greyed row with a reason stays reachable"
        );
        assert_eq!(next_row(&rows, 3, "ArrowDown"), Some(4));
        assert_eq!(next_row(&rows, 4, "ArrowDown"), Some(0), "wraps");
        assert_eq!(next_row(&rows, 0, "ArrowUp"), Some(4), "wraps backwards");
        assert_eq!(next_row(&rows, 0, "Home"), Some(0));
        assert_eq!(next_row(&rows, 1, "End"), Some(4));
        let mut silent = rows.clone();
        silent[3] = MenuRow::Entry(MenuEntry {
            reason: "",
            ..MenuEntry::blocked("Image", "")
        });
        assert_eq!(
            next_row(&silent, 1, "ArrowDown"),
            Some(4),
            "no reason, no focus"
        );
        assert_eq!(next_row(&rows, 0, "Enter"), None);
        let none = vec![MenuRow::Entry(MenuEntry {
            reason: "",
            ..MenuEntry::blocked("Only", "")
        })];
        assert_eq!(next_row(&none, 0, "ArrowDown"), None);
    }

    #[test]
    fn the_menu_mounts_with_every_row_kind() {
        fn app() -> Element {
            let mut picked = use_signal(|| None::<usize>);
            rsx! {
                MenuList {
                    id: "view-menu",
                    label: "View",
                    rows: rows(),
                    on_pick: move |i| picked.set(Some(i)),
                    on_close: move |_| picked.set(None),
                }
                p { "{picked:?}" }
            }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
        // A short label has no title (it would be read out twice).
        let html = dioxus_ssr::render(&dom);
        assert!(html.contains("class=\"menu-label\""), "{html}");
        assert!(!html.contains("title="), "{html}");
    }

    #[test]
    fn only_a_label_that_can_be_cut_carries_its_full_text_as_a_title() {
        assert_eq!(label_title("Undo"), None);
        let at_limit = "x".repeat(LABEL_LIMIT);
        assert_eq!(label_title(&at_limit), None);
        // Counted in characters, like the stylesheet's limit, not in bytes.
        assert_eq!(label_title(&"é".repeat(LABEL_LIMIT)), None);
        let long = format!("{at_limit}.rlabel");
        assert_eq!(label_title(&long), Some(long.clone()));
        assert!(
            include_str!("../styles/shell.css")
                .contains(".menu-label { white-space:nowrap; max-width:48ch;"),
            "the limit here is the stylesheet's"
        );
        // 55 characters: a recent file with a long name.
        const LONG: &str = "shipping-labels-for-the-spring-catalogue-final-2.rlabel";
        assert!(LONG.chars().count() > LABEL_LIMIT);
        fn app() -> Element {
            rsx! {
                MenuList {
                    id: "file-menu",
                    label: "File",
                    rows: vec![MenuRow::Entry(MenuEntry::command(LONG, ""))],
                    on_pick: move |_| {},
                    on_close: move |_| {},
                }
            }
        }
        let mut dom = VirtualDom::new(app);
        dom.rebuild_in_place();
        let html = dioxus_ssr::render(&dom);
        assert!(
            html.contains(&format!("class=\"menu-label\" title=\"{LONG}\"")),
            "{html}"
        );
    }
}
