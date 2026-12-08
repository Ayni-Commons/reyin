//! Settings > Layout: what the Design toolbar shows, the order of the tool rail
//! and the workspace reset. This pane owns no state: the toolbar items belong to
//! `toolbar_layout` and the rail order to `rail_layout`; it only calls their
//! setters.
use crate::toolbar_layout::{self, Item};
use crate::ui::field::CheckField;
use dioxus::prelude::*;

/// What the last rail move did, read out by the status line.
static RAIL_STATUS: GlobalSignal<String> = Signal::global(String::new);

/// Which move button was pressed.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Move {
    Up,
    Down,
    Other,
}

/// Where the keyboard goes after a move: the pressed button, unless the move
/// disabled it (first or last place), then the opposite button, or the row's
/// name when the tile is alone in its group.
fn focus_after_move(id: &str, pressed: Move, position: usize, len: usize) -> String {
    let at_top = position == 0;
    let at_bottom = position + 1 == len;
    match pressed {
        _ if at_top && at_bottom => format!("settings-rail-name-{id}"),
        Move::Up if at_top => format!("settings-rail-down-{id}"),
        Move::Down if at_bottom => format!("settings-rail-up-{id}"),
        Move::Up => format!("settings-rail-up-{id}"),
        Move::Down => format!("settings-rail-down-{id}"),
        Move::Other => format!("settings-rail-other-{id}"),
    }
}

fn move_and_say(id: &str, section: usize, before: Option<&str>, pressed: Move) {
    crate::rail_layout::move_tile(id, section, before);
    let order = crate::rail_layout::ORDER.peek().clone();
    let Some((group, position, len)) = order.iter().enumerate().find_map(|(g, tiles)| {
        tiles
            .iter()
            .position(|t| t == id)
            .map(|p| (g, p, tiles.len()))
    }) else {
        return;
    };
    let name = crate::shell::rail_tile_label(id);
    let group_name = if group == 0 { "upper" } else { "lower" };
    let done = match pressed {
        Move::Up => "moved up",
        Move::Down => "moved down",
        Move::Other => "moved to the other group",
    };
    *RAIL_STATUS.write() = format!(
        "{name} {done}, now {} of {len} in the {group_name} group.",
        position + 1
    );
    crate::library_panel::focus_after_render(&focus_after_move(id, pressed, position, len));
}

#[component]
pub(crate) fn LayoutPane() -> Element {
    let mut layout_reset = use_signal(|| false);
    // A status from an earlier visit is not read out again.
    use_hook(|| RAIL_STATUS.write().clear());
    let config = toolbar_layout::CONFIG();
    let order = crate::rail_layout::ORDER();
    rsx! {
        fieldset { class: "settings-group", id: "settings-toolbar-items",
            legend { "Top bar" }
            p { class: "field-hint",
                "The label size, the paper, Settings, the queue and Print are always on the bar. Items that do not fit move into its More menu."
            }
            for item in Item::ALL {
                CheckField {
                    key: "{item.id()}",
                    id: "settings-toolbar-{item.id()}",
                    label: item.label(),
                    checked: config.has(item),
                    on_toggle: move |on: bool| toolbar_layout::set_item(item, on),
                }
            }
            CheckField {
                id: "settings-toolbar-compact",
                label: "Compact: icons only",
                checked: config.compact,
                on_toggle: move |on: bool| toolbar_layout::set_compact(on),
                hint: "Hides the button text. Each button still says what it does when you point at it.",
            }
        }
        fieldset { class: "settings-group", id: "settings-rail-order",
            legend { "Tool rail order" }
            for (section, tiles) in order.iter().enumerate() {
                ul {
                    key: "rail-group-{section}",
                    class: "settings-rail-list",
                    "aria-label": if section == 0 { "Upper tools" } else { "Lower tools" },
                    for (position, id) in tiles.iter().enumerate() {
                        {
                            let name = crate::shell::rail_tile_label(id);
                            let up_id = id.clone();
                            let down_id = id.clone();
                            let other_id = id.clone();
                            let before = position.checked_sub(1).and_then(|i| tiles.get(i)).cloned();
                            let after = tiles.get(position + 2).cloned();
                            let last = position + 1 == tiles.len();
                            rsx! {
                                li { key: "{id}", class: "settings-rail-row",
                                    span { id: "settings-rail-name-{id}", class: "settings-rail-name", tabindex: "-1", "{name}" }
                                    button {
                                        id: "settings-rail-up-{id}",
                                        r#type: "button", class: "small",
                                        disabled: position == 0,
                                        "aria-label": "Move {name} up",
                                        onclick: move |_| move_and_say(&up_id, section, before.as_deref(), Move::Up),
                                        "Move up"
                                    }
                                    button {
                                        id: "settings-rail-down-{id}",
                                        r#type: "button", class: "small",
                                        disabled: last,
                                        "aria-label": "Move {name} down",
                                        onclick: move |_| move_and_say(&down_id, section, after.as_deref(), Move::Down),
                                        "Move down"
                                    }
                                    button {
                                        id: "settings-rail-other-{id}",
                                        r#type: "button", class: "small",
                                        "aria-label": "Move {name} to the other group",
                                        onclick: move |_| move_and_say(&other_id, 1 - section, None, Move::Other),
                                        "Other group"
                                    }
                                }
                            }
                        }
                    }
                }
            }
            button {
                id: "settings-rail-reset",
                r#type: "button",
                onclick: move |_| {
                    crate::rail_layout::reset();
                    *RAIL_STATUS.write() = "The rail order was reset.".to_owned();
                },
                "Reset order"
            }
            p { id: "settings-rail-status", class: "field-hint", role: "status", "{RAIL_STATUS}" }
        }
        div { class: "settings-action",
            button {
                id: "settings-reset-layout",
                r#type: "button",
                onclick: move |_| {
                    crate::menu_bar::reset_layout();
                    layout_reset.set(true);
                },
                "Reset the workspace layout"
            }
            p { class: "field-hint", "Closes the side panels, expands every group in the side panels and puts the top bar and the rail back as they were. Your other settings stay as they are." }
            p { class: "field-hint", role: "status",
                if layout_reset() {
                    "The workspace layout was reset."
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_move_button_reorders_the_rail_and_says_so() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        fn app() -> Element {
            use_hook(|| {
                crate::rail_layout::reset();
                let lower = crate::rail_layout::ORDER()[1].clone();
                move_and_say(&lower[1], 1, Some(&lower[0]), Move::Up);
                let moved = crate::rail_layout::ORDER()[1].clone();
                assert_eq!(moved[0], lower[1]);
                assert_eq!(moved[1], lower[0]);
                let said = RAIL_STATUS.peek().clone();
                assert!(
                    said.contains("moved up, now 1 of 3 in the lower group"),
                    "{said}"
                );
                crate::rail_layout::reset();
            });
            rsx! {}
        }
        VirtualDom::new(app).rebuild_in_place();
    }

    #[test]
    fn focus_leaves_a_button_the_move_disabled() {
        assert_eq!(
            focus_after_move("a", Move::Up, 0, 3),
            "settings-rail-down-a"
        );
        assert_eq!(
            focus_after_move("a", Move::Down, 2, 3),
            "settings-rail-up-a"
        );
        assert_eq!(focus_after_move("a", Move::Up, 1, 3), "settings-rail-up-a");
        assert_eq!(
            focus_after_move("a", Move::Down, 1, 3),
            "settings-rail-down-a"
        );
        assert_eq!(
            focus_after_move("a", Move::Other, 0, 1),
            "settings-rail-name-a"
        );
        assert_eq!(
            focus_after_move("a", Move::Other, 2, 4),
            "settings-rail-other-a"
        );
    }

    #[test]
    fn the_rail_itself_has_no_customize_button() {
        let shell = include_str!("shell.rs");
        let shell = &shell[..shell.find("#[cfg(test)]").unwrap_or(shell.len())];
        for gone in ["rail-customize", "\"Customize\"", "draggable"] {
            assert!(!shell.contains(gone), "{gone}");
        }
    }
}
