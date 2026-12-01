//! The "..." menu in the Inspector title (P-17): Lock, Hide, Duplicate and Delete.
//!
//! The actions are plain functions on the editor so tests can drive them; the
//! component only draws the button and the menu list.

use dioxus::prelude::*;
use reyin_editor_core::Editor;

use crate::actions;
use crate::inspector::refusal;
use crate::inspector::selection;
use crate::ui::menu::{MenuEntry, MenuList, MenuRow};

/// What a menu row does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TitleAction {
    ToggleLock,
    ToggleHide,
    Duplicate,
    Delete,
}

/// The rows of the menu for the current selection, in display order. The row
/// index is mapped back to an action by [`rows_actions`].
pub(crate) fn rows(
    all_locked: bool,
    any_locked: bool,
    all_hidden: bool,
    count: usize,
) -> Vec<MenuRow> {
    let lock = if all_locked { "Unlock" } else { "Lock" };
    let hide = if all_hidden { "Show" } else { "Hide" };
    let hide_row = if all_locked && !all_hidden {
        MenuEntry::blocked(hide, "Unlock it first: a locked layer cannot be hidden.")
    } else {
        MenuEntry::command(hide, "")
    };
    let duplicate = if any_locked {
        MenuEntry::blocked("Duplicate", "Unlock it first: a locked layer is read-only.")
    } else if count == 1 {
        MenuEntry::command("Duplicate", "Ctrl/Cmd+D")
    } else {
        MenuEntry::blocked("Duplicate", "Select one element to duplicate it.")
    };
    let delete = if all_locked {
        MenuEntry::blocked(
            "Delete",
            "Unlock it first: a locked layer cannot be deleted.",
        )
    } else if count > 1 {
        MenuEntry::command("Delete selected", "Delete")
    } else {
        MenuEntry::command("Delete", "Delete")
    };
    vec![
        MenuRow::Entry(MenuEntry::command(lock, "")),
        MenuRow::Entry(hide_row),
        MenuRow::Entry(duplicate),
        MenuRow::Separator,
        MenuRow::Entry(delete),
    ]
}

/// The action behind each row index of [`rows`] (None for the separator).
pub(crate) fn row_action(index: usize) -> Option<TitleAction> {
    match index {
        0 => Some(TitleAction::ToggleLock),
        1 => Some(TitleAction::ToggleHide),
        2 => Some(TitleAction::Duplicate),
        4 => Some(TitleAction::Delete),
        _ => None,
    }
}

/// Run one action. Returns the new selection for Duplicate/Delete
/// (`Some(None)` clears the selection) or `None` when it did not change.
pub(crate) fn run(
    ed: &mut Editor,
    indices: &[usize],
    action: TitleAction,
) -> Result<Option<Option<usize>>, String> {
    let any_locked = indices.iter().any(|i| {
        ed.document()
            .elements
            .get(*i)
            .is_some_and(|e| e.common().locked)
    });
    if any_locked && matches!(action, TitleAction::Duplicate | TitleAction::Delete) {
        return Err(refusal("unlock the locked layer first"));
    }
    match action {
        TitleAction::ToggleLock => {
            let all = indices.iter().all(|i| {
                ed.document()
                    .elements
                    .get(*i)
                    .is_some_and(|e| e.common().locked)
            });
            actions::props::set_locked_all(ed, indices, !all).map_err(refusal)?;
            Ok(None)
        }
        TitleAction::ToggleHide => {
            let all = indices.iter().all(|i| {
                ed.document()
                    .elements
                    .get(*i)
                    .is_some_and(|e| e.common().hidden)
            });
            actions::props::set_hidden_all(ed, indices, !all).map_err(refusal)?;
            Ok(None)
        }
        TitleAction::Duplicate => match indices {
            [i] => {
                let copy = ed.duplicate(*i).map_err(refusal)?;
                Ok(Some(Some(copy)))
            }
            _ => Err(refusal("select one element to duplicate it")),
        },
        TitleAction::Delete => {
            actions::props::delete_selected(ed, indices).map_err(refusal)?;
            Ok(Some(None))
        }
    }
}

/// The "..." button and its menu.
#[component]
pub(crate) fn TitleMenu(
    mut editor: Signal<Editor>,
    mut selected: Signal<Option<usize>>,
    indices: Vec<usize>,
    mut note: Signal<String>,
) -> Element {
    let mut open = use_signal(|| false);
    let (all_locked, any_locked, all_hidden) = {
        let ed = editor.read();
        let els: Vec<_> = indices
            .iter()
            .filter_map(|i| ed.document().elements.get(*i))
            .collect();
        (
            !els.is_empty() && els.iter().all(|e| e.common().locked),
            els.iter().any(|e| e.common().locked),
            !els.is_empty() && els.iter().all(|e| e.common().hidden),
        )
    };
    let menu_rows = rows(all_locked, any_locked, all_hidden, indices.len());
    let button_id = "insp-title-menu-button";
    rsx! {
        div { class: "insp-title-menu",
            button {
                id: "{button_id}",
                class: "insp-more",
                r#type: "button",
                "aria-haspopup": "menu",
                "aria-expanded": "{open()}",
                "aria-label": "More actions: lock, hide, duplicate, delete",
                title: "Lock, hide, duplicate, delete",
                onclick: move |_| open.set(!open()),
                "\u{22EF}"
            }
            if open() {
                div { class: "insp-title-menu-pop",
                    MenuList {
                        id: "insp-title-menu",
                        label: "Element actions".to_string(),
                        rows: menu_rows,
                        on_pick: move |row: usize| {
                            open.set(false);
                            let Some(action) = row_action(row) else { return };
                            let result = run(&mut editor.write(), &indices, action);
                            match result {
                                Ok(next) => {
                                    note.set(String::new());
                                    if let Some(next) = next {
                                        selection::clear_multi();
                                        selected.set(next);
                                    }
                                }
                                Err(msg) => note.set(msg),
                            }
                        },
                        on_close: move |_| open.set(false),
                    }
                }
            }
        }
    }
}
