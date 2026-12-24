//! The right-click menu for a canvas element or a layer row.
//!
//! It is multi-selection aware: Copy/Cut/Paste/Duplicate/Delete,
//! Select all, Align, Distribute and the quarter-turn rotation act on the whole
//! canvas selection. Order/lock/hide/rename stay single-element commands.

use crate::actions::canvas as canvas_actions;
use crate::actions::{self, Action, Available, CLIPBOARD, MENU, RENAMING};

/// Ask for the Layers card's rename box, showing the panel stack first (it can
/// be collapsed with the Design defaults).
pub(crate) fn begin_rename() {
    *crate::shell::LAYERS_OPEN.write() = true;
    crate::panel_dock::reveal_location(crate::panel_dock::Panel::Layers.location());
    *RENAMING.write() = true;
}
use crate::canvas::geometry::rotate_step;
use crate::canvas::selection::{self, Selection};
use dioxus::prelude::*;
use reyin_editor_core::{Editor, LayerMove};

/// Whether a context-menu action makes sense now. A locked layer is read-only
/// (D-06): copy, paste and unlock stay available; hide, rename, cut, duplicate,
/// delete and reorder are disabled instead of silently doing nothing.
pub(crate) fn row_enabled(a: &Available, act: Action) -> bool {
    match act {
        Action::Copy => a.has_target,
        Action::Paste => a.can_paste,
        Action::ToggleLock => a.has_target,
        Action::Move(LayerMove::ToFront | LayerMove::Forward) if !a.locked => {
            a.has_target && !a.at_top
        }
        Action::Move(LayerMove::Backward | LayerMove::ToBack) if !a.locked => {
            a.has_target && !a.at_bottom
        }
        _ if a.locked => false,
        Action::Move(_) => false,
        _ => a.has_target,
    }
}

/// A command the multi-selection menu can run.
#[derive(Clone, Copy)]
enum MenuCommand {
    Copy,
    Cut,
    Paste,
    Duplicate,
    Delete,
    SelectAll,
    Align(canvas_actions::Align),
    Distribute(canvas_actions::Distribute),
    Rotate,
}

fn run_command(
    command: MenuCommand,
    mut editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
    indices: &[usize],
) {
    match command {
        // Clipboard/delete go through the shared actions::run dispatcher so the
        // menu bar, the canvas keyboard and this menu use one command model.
        MenuCommand::Copy => {
            actions::run(editor, selected, Action::Copy);
        }
        MenuCommand::Cut => {
            actions::run(editor, selected, Action::Cut);
        }
        MenuCommand::Paste => {
            actions::run(editor, selected, Action::Paste);
        }
        MenuCommand::Duplicate => {
            actions::run(editor, selected, Action::Duplicate);
        }
        MenuCommand::Delete => {
            actions::run(editor, selected, Action::Delete);
        }
        MenuCommand::SelectAll => {
            let len = editor.read().document().elements.len();
            let mut next = Selection::default();
            next.select_all(len);
            selection::publish(selected, next);
        }
        MenuCommand::Align(align) => {
            canvas_actions::align_selection(&mut editor.write(), indices, align);
        }
        MenuCommand::Distribute(distribute) => {
            canvas_actions::distribute_selection(&mut editor.write(), indices, distribute);
        }
        MenuCommand::Rotate => {
            if let Some(index) = selection::SELECTION.peek().primary() {
                let current = {
                    let ed = editor.read();
                    canvas_actions::rotation_of(&ed, index)
                };
                if let Some(current) = current {
                    let next = rotate_step(current, 1);
                    if let Err(why) = canvas_actions::turn(&mut editor.write(), index, next) {
                        crate::ui::toast::push(crate::ui::toast::ToastKind::Warning, why);
                    }
                }
            }
        }
    }
}

/// The open context menu (if any) with a click-away backdrop. Mount it once.
#[component]
pub fn ContextMenu(editor: Signal<Editor>, selected: Signal<Option<usize>>) -> Element {
    let Some(menu) = MENU() else {
        return rsx! {};
    };
    let current_selection = selection::SELECTION();
    let indices = current_selection.indices();
    let menu_indices = indices.clone();
    let multi = indices.len() > 1;
    let can_paste =
        !selection::CLIPBOARD.peek().is_empty() || actions::CLIPBOARD.peek().element.is_some();
    let has_elements = !editor.read().document().elements.is_empty();
    let has_selection = !current_selection.is_empty();
    // Locked elements are read-only: Cut, Delete and Rotate stay disabled when
    // every selected element is locked.
    let (can_modify, primary_unlocked) = {
        let ed = editor.read();
        let unlocked = indices
            .iter()
            .filter(|index| {
                ed.document()
                    .elements
                    .get(**index)
                    .is_some_and(|element| !element.common().locked)
            })
            .count();
        let primary_unlocked = current_selection.primary().is_some_and(|index| {
            ed.document()
                .elements
                .get(index)
                .is_some_and(|element| !element.common().locked)
        });
        (unlocked > 0, primary_unlocked)
    };
    let rotation = primary_unlocked
        .then(|| {
            current_selection
                .primary()
                .and_then(|index| canvas_actions::rotation_of(&editor.read(), index))
        })
        .flatten();
    let available = actions::available(&editor.read(), &CLIPBOARD.read(), menu.target);
    // One single-element row: label, shortcut hint, enabled, and what it does.
    let item = move |label: &'static str, hint: &'static str, enabled: bool, act: Action| {
        rsx! {
            button {
                class: "menu-item",
                role: "menuitem",
                disabled: !enabled,
                // Keep the keyboard focus where it was, so shortcuts keep working.
                onmousedown: move |e| e.prevent_default(),
                onclick: move |_| {
                    *MENU.write() = None;
                    actions::run(editor, selected, act);
                },
                span { "{label}" }
                span { class: "menu-hint", "{hint}" }
            }
        }
    };
    // One multi-selection row.
    let multi_item =
        move |label: &'static str, hint: &'static str, enabled: bool, command: MenuCommand| {
            let chosen = menu_indices.clone();
            rsx! {
                button {
                    class: "menu-item",
                    role: "menuitem",
                    disabled: !enabled,
                    onmousedown: move |e| e.prevent_default(),
                    onclick: move |_| {
                        *MENU.write() = None;
                        run_command(command, editor, selected, &chosen);
                    },
                    span { "{label}" }
                    span { class: "menu-hint", "{hint}" }
                }
            }
        };
    rsx! {
        div {
            class: "menu-backdrop",
            onmousedown: move |e| { e.prevent_default(); *MENU.write() = None; },
            oncontextmenu: move |e| { e.prevent_default(); *MENU.write() = None; },
        }
        div {
            class: "context-menu",
            role: "menu",
            // Kept on screen: never past the right or bottom edge of the window.
            style: "left:min({menu.x}px, calc(100vw / var(--ui-scale) - 230px)); top:min({menu.y}px, calc(100vh / var(--ui-scale) - 460px));",
            {multi_item("Copy", cmd_hint!("", "+C"), has_selection, MenuCommand::Copy)}
            {multi_item("Cut", cmd_hint!("", "+X"), can_modify, MenuCommand::Cut)}
            {multi_item("Paste", cmd_hint!("", "+V"), can_paste, MenuCommand::Paste)}
            {multi_item("Duplicate", cmd_hint!("", "+D"), can_modify, MenuCommand::Duplicate)}
            {multi_item("Delete", "Del", can_modify, MenuCommand::Delete)}
            hr {}
            {multi_item("Select all", cmd_hint!("", "+A"), has_elements, MenuCommand::SelectAll)}
            {multi_item("Rotate 90 degrees", "", rotation.is_some(), MenuCommand::Rotate)}
            if indices.len() >= 2 {
                hr {}
                {multi_item("Align left", "", true, MenuCommand::Align(canvas_actions::Align::Left))}
                {multi_item("Align centre", "", true, MenuCommand::Align(canvas_actions::Align::Centre))}
                {multi_item("Align right", "", true, MenuCommand::Align(canvas_actions::Align::Right))}
                {multi_item("Align top", "", true, MenuCommand::Align(canvas_actions::Align::Top))}
                {multi_item("Align middle", "", true, MenuCommand::Align(canvas_actions::Align::Middle))}
                {multi_item("Align bottom", "", true, MenuCommand::Align(canvas_actions::Align::Bottom))}
                if indices.len() >= 3 {
                    {multi_item("Distribute horizontally", "", true, MenuCommand::Distribute(canvas_actions::Distribute::Horizontal))}
                    {multi_item("Distribute vertically", "", true, MenuCommand::Distribute(canvas_actions::Distribute::Vertical))}
                }
            }
            if !multi {
                hr {}
                {item("Bring to front", "", row_enabled(&available, Action::Move(LayerMove::ToFront)), Action::Move(LayerMove::ToFront))}
                {item("Forward", "", row_enabled(&available, Action::Move(LayerMove::Forward)), Action::Move(LayerMove::Forward))}
                {item("Backward", "", row_enabled(&available, Action::Move(LayerMove::Backward)), Action::Move(LayerMove::Backward))}
                {item("Send to back", "", row_enabled(&available, Action::Move(LayerMove::ToBack)), Action::Move(LayerMove::ToBack))}
                hr {}
                {item(if available.locked { "Unlock" } else { "Lock" }, "", row_enabled(&available, Action::ToggleLock), Action::ToggleLock)}
                {item(if available.hidden { "Show" } else { "Hide" }, "", row_enabled(&available, Action::ToggleHide), Action::ToggleHide)}
                button {
                    class: "menu-item",
                    role: "menuitem",
                    disabled: !(available.has_target && !available.locked),
                    onmousedown: move |e| e.prevent_default(),
                    onclick: move |_| {
                        *MENU.write() = None;
                        begin_rename();
                    },
                    span { "Rename" }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn available(locked: bool) -> Available {
        let mut ed = Editor::new(crate::test_label_document(40_000, 40_000));
        ed.apply(reyin_editor_core::Command::PatchElement {
            index: 0,
            patch: reyin_editor_core::ElementPatch::Locked { locked },
        })
        .expect("patch lock");
        actions::available(&ed, &actions::Clip::default(), Some(0))
    }

    #[test]
    fn rename_from_the_context_menu_shows_the_panels() {
        let _guard = crate::storage::TEST_SETTINGS_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        fn app() -> Element {
            use_hook(|| {
                crate::close_panels();
                begin_rename();
                assert!(crate::panels_open(), "the panel stack opens");
                assert!(RENAMING(), "the rename box is requested");
            });
            rsx! { span { "ok" } }
        }
        let mut dom = VirtualDom::new(app);
        assert!(!dom.rebuild_to_vec().edits.is_empty());
        // Leave the shared state collapsed for the other tests.
        fn reset() -> Element {
            *RENAMING.write() = false;
            crate::close_panels();
            rsx! { span { "reset" } }
        }
        let mut reset = VirtualDom::new(reset);
        reset.rebuild_to_vec();
    }

    #[test]
    fn a_locked_layer_disables_edits_but_keeps_copy_paste_and_unlock() {
        let locked = available(true);
        assert!(locked.locked);
        assert!(row_enabled(&locked, Action::Copy));
        assert!(row_enabled(&locked, Action::ToggleLock));
        for disabled in [
            Action::Cut,
            Action::Duplicate,
            Action::Delete,
            Action::ToggleHide,
            Action::Move(LayerMove::Forward),
        ] {
            assert!(!row_enabled(&locked, disabled), "{disabled:?}");
        }
        let unlocked = available(false);
        assert!(row_enabled(&unlocked, Action::Delete));
        assert!(row_enabled(&unlocked, Action::ToggleHide));
        assert!(row_enabled(&unlocked, Action::Move(LayerMove::Forward)));
    }
}
