//! What the layer buttons, keyboard shortcuts and right-click menu all do. The
//! logic works on plain values (no signals) so it is unit tested; the UI only
//! calls perform and shows the result.
//!
//! Shared registry, shortcut table, clipboard, menu enablement and the
//! dispatcher live here. The commands themselves are split by area so parallel
//! packages add to their own file: actions/canvas.rs,
//! actions/props.rs, actions/layers.rs.

pub(crate) mod canvas;
pub(crate) mod layers;
pub(crate) mod props;
pub(crate) mod shortcuts;

use dioxus::prelude::*;
use reyin_editor_core::{Editor, LayerMove};
use reyin_model::label::Element as LabelElement;

/// The in-app clipboard: the last copied or cut element and how many times it
/// was pasted (each paste steps further from the original).
#[derive(Clone, Default)]
pub(crate) struct Clip {
    pub(crate) element: Option<LabelElement>,
    pub(crate) pastes: u32,
}

/// Things a user can do to the selected element (or the label).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Copy,
    Cut,
    Paste,
    Duplicate,
    Delete,
    Move(LayerMove),
    ToggleLock,
    ToggleHide,
    Undo,
    Redo,
    ClearSelection,
}

/// What a key press asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyAction {
    Do(Action),
    /// Move the selection by this many micrometres (x, y).
    Nudge(i32, i32),
    /// Select every element.
    SelectAll,
}

/// A small and a big nudge step (0.5 mm, 5 mm), in micrometres.
pub(crate) const NUDGE_SMALL_UM: i32 = 500;
pub(crate) const NUDGE_BIG_UM: i32 = 5_000;

/// True while a text box, a list, or a dialog or menu holds the focus (the
/// Inspector and tool drawers, `.sheet`, are part of the editor and do not count): editing
/// shortcuts then belong to it and are never taken (UI-16). Kept up to date by
/// `track_text_focus`.
pub(crate) static TEXT_EDITING: GlobalSignal<bool> = Signal::global(|| false);

/// Report focus changes from the page into `TEXT_EDITING`. Call once at start.
pub(crate) fn track_text_focus() {
    spawn(async move {
        let js = r#"
const text = (a) => {
  if (!a) return false;
  if (a.isContentEditable || a.tagName === 'TEXTAREA' || a.tagName === 'SELECT') return true;
  if (a.tagName === 'INPUT') {
    return !['checkbox','radio','button','submit','reset','range','color','file'].includes(a.type);
  }
  return !!a.closest && !!a.closest('dialog:not(.sheet), [role=dialog], [role=menu], [role=listbox]');
};
const send = () => dioxus.send(text(document.activeElement));
document.addEventListener('focusin', send, true);
document.addEventListener('keydown', send, true);
document.addEventListener('focusout', () => setTimeout(send, 0), true);
send();
"#;
        let mut eval = document::eval(js);
        while let Ok(editing) = eval.recv::<bool>().await {
            if *TEXT_EDITING.peek() != editing {
                *TEXT_EDITING.write() = editing;
            }
        }
    });
}

/// The shortcut table. `key` is `KeyboardEvent.key`; `command` is Cmd (macOS) or Ctrl.
pub(crate) fn key_action(key: &str, command: bool, shift: bool) -> Option<KeyAction> {
    use KeyAction::{Do, Nudge, SelectAll};
    let step = if shift { NUDGE_BIG_UM } else { NUDGE_SMALL_UM };
    if command {
        return match key.to_ascii_lowercase().as_str() {
            "a" if !shift => Some(SelectAll),
            "c" if !shift => Some(Do(Action::Copy)),
            "x" if !shift => Some(Do(Action::Cut)),
            "v" if !shift => Some(Do(Action::Paste)),
            "d" if !shift => Some(Do(Action::Duplicate)),
            "z" if shift => Some(Do(Action::Redo)),
            "z" => Some(Do(Action::Undo)),
            "y" if !shift => Some(Do(Action::Redo)),
            _ => None,
        };
    }
    match key {
        "Delete" | "Backspace" => Some(Do(Action::Delete)),
        "Escape" => Some(Do(Action::ClearSelection)),
        "ArrowLeft" => Some(Nudge(-step, 0)),
        "ArrowRight" => Some(Nudge(step, 0)),
        "ArrowUp" => Some(Nudge(0, -step)),
        "ArrowDown" => Some(Nudge(0, step)),
        _ => None,
    }
}

/// Run `action`. `sel` is updated (a deleted element is deselected, a pasted
/// one selected). Returns whether the label changed.
pub(crate) fn perform(
    ed: &mut Editor,
    clip: &mut Clip,
    sel: &mut Option<usize>,
    action: Action,
) -> bool {
    let len = ed.document().elements.len();
    let cur = sel.filter(|i| *i < len);
    match (action, cur) {
        (Action::Copy, Some(i)) => layers::copy(ed, clip, i),
        (Action::Cut, Some(i)) => layers::cut(ed, clip, sel, i),
        (Action::Paste, _) => layers::paste(ed, clip, sel),
        (Action::Duplicate, Some(i)) => layers::duplicate(ed, sel, i),
        (Action::Delete, Some(i)) => layers::delete(ed, sel, i),
        (Action::Move(to), Some(i)) => layers::reorder(ed, sel, i, to),
        (Action::ToggleLock, Some(i)) => props::toggle_locked(ed, i),
        (Action::ToggleHide, Some(i)) => props::toggle_hidden(ed, i),
        // Indices shift under undo and redo, so the selection follows the element by
        // its id: it stays selected if it still exists, else nothing is selected (a
        // later Delete must never hit a different element).
        (Action::Undo, _) => {
            let id = selected_id(ed, cur);
            let done = ed.undo().is_some();
            *sel = index_of_id(ed, id.as_deref());
            done
        }
        (Action::Redo, _) => {
            let id = selected_id(ed, cur);
            let done = ed.redo().is_some();
            *sel = index_of_id(ed, id.as_deref());
            done
        }
        (Action::ClearSelection, _) => canvas::clear_selection(sel),
        _ => false,
    }
}

/// The id of the selected element, if any.
fn selected_id(ed: &Editor, sel: Option<usize>) -> Option<String> {
    sel.and_then(|i| ed.document().elements.get(i))
        .map(|el| el.common().id.clone())
}

/// Where the element with this id is now, if it still exists.
fn index_of_id(ed: &Editor, id: Option<&str>) -> Option<usize> {
    let id = id?;
    ed.document()
        .elements
        .iter()
        .position(|el| el.common().id == id)
}

/// Which actions make sense right now (for greying out menu items).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Available {
    pub(crate) has_target: bool,
    pub(crate) can_paste: bool,
    pub(crate) at_top: bool,
    pub(crate) at_bottom: bool,
    /// The target is unlocked and can be cut/deleted/rotated.
    pub(crate) can_modify: bool,
    pub(crate) locked: bool,
    pub(crate) hidden: bool,
}

pub(crate) fn available(ed: &Editor, clip: &Clip, target: Option<usize>) -> Available {
    let len = ed.document().elements.len();
    let el = target.and_then(|i| ed.document().elements.get(i));
    Available {
        has_target: el.is_some(),
        can_paste: clip.element.is_some(),
        at_top: target.is_some_and(|i| i + 1 >= len),
        at_bottom: target.is_none_or(|i| i == 0),
        can_modify: el.is_some_and(|e| !e.common().locked),
        locked: el.is_some_and(|e| e.common().locked),
        hidden: el.is_some_and(|e| e.common().hidden),
    }
}

/// The clipboard, shared by every part of the editor.
pub(crate) static CLIPBOARD: GlobalSignal<Clip> = Signal::global(Clip::default);

/// The open right-click menu: where, and which layer it is for.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct MenuState {
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) target: Option<usize>,
}
pub(crate) static MENU: GlobalSignal<Option<MenuState>> = Signal::global(|| None);

/// Set while the layer-name box is open (from the Rename button or the menu).
pub(crate) static RENAMING: GlobalSignal<bool> = Signal::global(|| false);

/// The multi-selection clipboard/delete commands have one implementation, in
/// `actions::canvas::perform_selection`. The menu bar, the canvas keyboard and
/// the context menu all route these actions through `run`, so a multi-selection
/// behaves the same everywhere.
fn multi_action(action: Action) -> Option<crate::actions::canvas::CanvasAction> {
    use crate::actions::canvas::CanvasAction;
    match action {
        Action::Copy => Some(CanvasAction::Copy),
        Action::Cut => Some(CanvasAction::Cut),
        Action::Paste => Some(CanvasAction::Paste),
        Action::Duplicate => Some(CanvasAction::Duplicate),
        Action::Delete => Some(CanvasAction::Delete),
        _ => None,
    }
}

/// Run `action` on the editor and selection signals.
pub(crate) fn run(
    mut editor: Signal<Editor>,
    mut selected: Signal<Option<usize>>,
    action: Action,
) -> bool {
    if let Some(canvas_action) = multi_action(action) {
        use crate::canvas::selection::{CLIPBOARD as CANVAS_CLIPBOARD, SELECTION, Selection};
        let mut indices = SELECTION.peek().indices();
        if indices.is_empty()
            && let Some(index) = *selected.peek()
        {
            indices.push(index);
        }
        let mut clip = CANVAS_CLIPBOARD.peek().clone();
        // A single-element menu copy before the canvas was ever used lives in the
        // old clipboard; use it as the paste source when the canvas one is empty.
        if canvas_action == crate::actions::canvas::CanvasAction::Paste && clip.is_empty() {
            let legacy = CLIPBOARD.peek().clone();
            if let Some(element) = legacy.element {
                clip.set(vec![element]);
                clip.pastes = legacy.pastes;
            }
        }
        let outcome =
            canvas::perform_selection(&mut editor.write(), &mut clip, &indices, canvas_action);
        if matches!(
            canvas_action,
            crate::actions::canvas::CanvasAction::Copy
                | crate::actions::canvas::CanvasAction::Cut
                | crate::actions::canvas::CanvasAction::Paste
        ) {
            *CANVAS_CLIPBOARD.write() = clip.clone();
            // Keep the legacy clipboard in step so menu items that ask whether
            // there is something to paste stay enabled. The paste itself always
            // prefers the canvas clipboard, so a multi-element clipboard pastes
            // all members even when the legacy element holds the first one.
            let mut legacy = CLIPBOARD.peek().clone();
            legacy.element = clip.elements.first().cloned();
            legacy.pastes = clip.pastes;
            *CLIPBOARD.write() = legacy;
        }
        if canvas_action == crate::actions::canvas::CanvasAction::Paste
            && !outcome.changed
            && !clip.images.is_empty()
        {
            crate::ui::toast::push(
                crate::ui::toast::ToastKind::Warning,
                "The clipboard images could not fit in this label.",
            );
        }
        if outcome.clear_selection {
            *SELECTION.write() = Selection::default();
            selected.set(None);
        } else if let Some(new_indices) = outcome.selection {
            let mut next = Selection::default();
            for index in new_indices {
                next.add(index);
            }
            let primary = next.primary();
            *SELECTION.write() = next;
            selected.set(primary);
        } else if indices.len() == 1 && SELECTION.peek().is_empty() {
            *SELECTION.write() = Selection::single(indices[0]);
        }
        return outcome.changed;
    }
    let mut sel = *selected.peek();
    let mut clip = CLIPBOARD.peek().clone();
    let changed = perform(&mut editor.write(), &mut clip, &mut sel, action);
    if matches!(action, Action::Copy | Action::Cut | Action::Paste) {
        *CLIPBOARD.write() = clip;
    }
    if matches!(action, Action::Undo | Action::Redo) {
        // Indices may have shifted: a multi-selection collapses to the element that
        // was followed by its id (or to nothing), so no stale index stays selected.
        use crate::canvas::selection::{
            SELECTION as CANVAS_SELECTION, Selection as CanvasSelection,
        };
        let next = match sel {
            Some(index) => CanvasSelection::single(index),
            None => CanvasSelection::default(),
        };
        if *CANVAS_SELECTION.peek() != next {
            *CANVAS_SELECTION.write() = next;
        }
    }
    if sel != *selected.peek() {
        selected.set(sel);
    }
    changed
}

/// What a key press asks for given where the focus is: a text box keeps its own
/// keys (Delete, arrows, Cmd+C, Cmd+Z, ...); anywhere else in Design the
/// editing shortcuts apply, the Inspector's buttons and fields included.
pub(crate) fn key_for_focus(
    in_text_box: bool,
    key: &str,
    command: bool,
    shift: bool,
) -> Option<KeyAction> {
    if in_text_box {
        return None;
    }
    key_action(key, command, shift)
}

/// Select every element (Cmd/Ctrl+A), from anywhere in the Design tab.
fn select_all(editor: Signal<Editor>, mut selected: Signal<Option<usize>>) {
    use crate::canvas::selection::{SELECTION, Selection};
    let len = editor.peek().document().elements.len();
    let mut next = Selection::default();
    next.select_all(len);
    let primary = next.primary();
    *SELECTION.write() = next;
    selected.set(primary);
}

/// Handle a key press from anywhere in the Design tab. Returns true when it was used.
pub(crate) fn handle_key(
    e: &KeyboardEvent,
    mut editor: Signal<Editor>,
    selected: Signal<Option<usize>>,
) -> bool {
    // Escape closes an open menu or dialog first, and does nothing else.
    if e.key() == Key::Escape {
        let mut closed = false;
        if MENU.peek().is_some() {
            *MENU.write() = None;
            closed = true;
        }
        if crate::menu_bar::OPEN_MENU.peek().is_some() {
            *crate::menu_bar::OPEN_MENU.write() = None;
            closed = true;
        }
        if crate::menu_bar::HELP.peek().is_some() {
            *crate::menu_bar::HELP.write() = None;
            closed = true;
        }
        if *crate::library_panel::BROWSE_OPEN.peek() {
            *crate::library_panel::BROWSE_OPEN.write() = false;
            closed = true;
        }
        if closed {
            e.stop_propagation();
            return true;
        }
    }
    let m = e.modifiers();
    let Some(k) = key_for_focus(
        *TEXT_EDITING.peek(),
        &e.key().to_string(),
        m.meta() || m.ctrl(),
        m.shift(),
    ) else {
        return false;
    };
    // On the desktop these three are system menu shortcuts (Cmd+Z, Shift+Cmd+Z, Cmd+D):
    // acting here as well could do them twice.
    if cfg!(feature = "desktop")
        && matches!(
            k,
            KeyAction::Do(Action::Undo | Action::Redo | Action::Duplicate)
        )
    {
        return false;
    }
    e.prevent_default();
    match k {
        KeyAction::Do(a) => {
            run(editor, selected, a);
        }
        KeyAction::Nudge(dx, dy) => {
            let indices = crate::canvas::selection::SELECTION.peek().indices();
            if indices.len() > 1 {
                canvas::nudge_selection(&mut editor.write(), &indices, dx, dy);
            } else if let Some(i) = *selected.peek() {
                canvas::nudge(&mut editor.write(), i, dx, dy);
            }
        }
        KeyAction::SelectAll => select_all(editor, selected),
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor() -> Editor {
        let mut ed = Editor::new(crate::test_label_document(40_000, 40_000));
        ed.delete_element(1).ok();
        ed.delete_element(0).ok();
        for k in [crate::palette::Kind::Text, crate::palette::Kind::Rect] {
            crate::palette::add(&mut ed, k).expect("add");
        }
        ed
    }

    fn ids(ed: &Editor) -> Vec<String> {
        ed.document()
            .elements
            .iter()
            .map(|e| e.common().id.clone())
            .collect()
    }

    #[test]
    fn the_shortcut_table() {
        use Action::*;
        use KeyAction::*;
        assert_eq!(key_action("Delete", false, false), Some(Do(Delete)));
        assert_eq!(key_action("Backspace", false, false), Some(Do(Delete)));
        assert_eq!(key_action("c", true, false), Some(Do(Copy)));
        assert_eq!(key_action("X", true, false), Some(Do(Cut)));
        assert_eq!(key_action("v", true, false), Some(Do(Paste)));
        assert_eq!(key_action("d", true, false), Some(Do(Duplicate)));
        assert_eq!(key_action("z", true, false), Some(Do(Undo)));
        assert_eq!(key_action("Z", true, true), Some(Do(Redo)));
        assert_eq!(key_action("Escape", false, false), Some(Do(ClearSelection)));
        assert_eq!(key_action("ArrowLeft", false, false), Some(Nudge(-500, 0)));
        assert_eq!(key_action("ArrowDown", false, true), Some(Nudge(0, 5000)));
        assert_eq!(key_action("a", true, false), Some(SelectAll));
        assert_eq!(key_action("c", false, false), None, "typing c is not copy");
        assert_eq!(key_action("Delete", true, false), None);
    }

    #[test]
    fn editing_keys_work_from_the_inspector_but_never_steal_a_text_box() {
        use Action::*;
        use KeyAction::*;
        // Focus on an Inspector button, a menu or the Layers list: not a text box.
        for (key, command, shift, want) in [
            ("z", true, false, Do(Undo)),
            ("z", true, true, Do(Redo)),
            ("Delete", false, false, Do(Delete)),
            ("Escape", false, false, Do(ClearSelection)),
            ("ArrowRight", false, false, Nudge(500, 0)),
            ("c", true, false, Do(Copy)),
            ("x", true, false, Do(Cut)),
            ("v", true, false, Do(Paste)),
            ("d", true, false, Do(Duplicate)),
            ("a", true, false, SelectAll),
        ] {
            assert_eq!(
                key_for_focus(false, key, command, shift),
                Some(want),
                "{key}"
            );
            // The same key inside a text box is left to the box.
            assert_eq!(
                key_for_focus(true, key, command, shift),
                None,
                "{key} in a text box"
            );
        }
    }

    #[test]
    fn undo_and_redo_keep_the_selected_element_selected() {
        let mut ed = editor();
        let mut clip = Clip::default();
        let mut sel = Some(1);
        // An edit of the selected element, then Undo and Redo: it stays selected.
        assert!(perform(&mut ed, &mut clip, &mut sel, Action::ToggleLock));
        assert!(perform(&mut ed, &mut clip, &mut sel, Action::Undo));
        assert_eq!(sel, Some(1), "still the rect");
        assert!(perform(&mut ed, &mut clip, &mut sel, Action::Redo));
        assert_eq!(sel, Some(1));
        // Unlock it again (a locked element cannot be reordered).
        assert!(perform(&mut ed, &mut clip, &mut sel, Action::Undo));
        // A reorder moves it; Undo follows the element, not the index.
        assert!(perform(
            &mut ed,
            &mut clip,
            &mut sel,
            Action::Move(reyin_editor_core::LayerMove::Backward)
        ));
        let moved = sel;
        assert!(perform(&mut ed, &mut clip, &mut sel, Action::Undo));
        assert_eq!(ids(&ed)[sel.expect("selected")], "rect");
        assert_ne!(sel, moved);
    }

    #[test]
    fn copy_paste_cut_delete_duplicate_and_undo_through_perform() {
        let mut ed = editor();
        let mut clip = Clip::default();
        let mut sel = Some(0);
        assert!(!perform(&mut ed, &mut clip, &mut sel, Action::Copy));
        assert!(perform(&mut ed, &mut clip, &mut sel, Action::Paste));
        assert_eq!(ids(&ed), ["text", "rect", "text-2"]);
        assert_eq!(sel, Some(2));
        assert!(perform(&mut ed, &mut clip, &mut sel, Action::Paste));
        assert_eq!(ids(&ed), ["text", "rect", "text-2", "text-3"]);
        // Undo removes the last paste; selection never dangles.
        assert!(perform(&mut ed, &mut clip, &mut sel, Action::Undo));
        assert_eq!(sel, None, "the pasted element is gone");
        assert_eq!(ids(&ed), ["text", "rect", "text-2"]);
        assert!(perform(&mut ed, &mut clip, &mut sel, Action::Undo));
        assert_eq!(sel, None);
        assert_eq!(ids(&ed), ["text", "rect"]);
        assert!(perform(&mut ed, &mut clip, &mut sel, Action::Redo));
        assert_eq!(sel, None, "redo leaves nothing selected");
        // Cut then paste moves an element to the top under a free id.
        sel = Some(0);
        assert!(perform(&mut ed, &mut clip, &mut sel, Action::Cut));
        assert_eq!(ids(&ed), ["rect", "text-2"]);
        assert_eq!(sel, None);
        assert!(perform(&mut ed, &mut clip, &mut sel, Action::Paste));
        assert_eq!(ids(&ed), ["rect", "text-2", "text"]);
        sel = Some(0);
        assert!(perform(&mut ed, &mut clip, &mut sel, Action::Duplicate));
        assert_eq!(sel, Some(1));
        assert!(perform(&mut ed, &mut clip, &mut sel, Action::Delete));
        assert_eq!(sel, None);
        assert_eq!(ids(&ed), ["rect", "text-2", "text"]);
    }

    #[test]
    fn actions_without_a_selection_or_clipboard_do_nothing() {
        let mut ed = editor();
        let mut clip = Clip::default();
        let mut sel = None;
        for a in [
            Action::Copy,
            Action::Cut,
            Action::Paste,
            Action::Duplicate,
            Action::Delete,
            Action::ToggleLock,
            Action::Move(LayerMove::ToFront),
        ] {
            assert!(!perform(&mut ed, &mut clip, &mut sel, a), "{a:?}");
        }
        assert_eq!(ids(&ed).len(), 2);
        sel = Some(99);
        assert!(!perform(&mut ed, &mut clip, &mut sel, Action::Delete));
    }

    #[test]
    fn order_lock_and_hide_through_perform() {
        let mut ed = editor();
        let mut clip = Clip::default();
        let mut sel = Some(0);
        assert!(perform(
            &mut ed,
            &mut clip,
            &mut sel,
            Action::Move(LayerMove::ToFront)
        ));
        assert_eq!(ids(&ed), ["rect", "text"]);
        assert_eq!(sel, Some(1));
        assert!(!perform(
            &mut ed,
            &mut clip,
            &mut sel,
            Action::Move(LayerMove::Forward)
        ));
        assert!(perform(&mut ed, &mut clip, &mut sel, Action::ToggleLock));
        assert!(ed.document().elements[1].common().locked);
        // Hide on a locked layer is refused; unlocking makes it work again.
        assert!(!perform(&mut ed, &mut clip, &mut sel, Action::ToggleHide));
        assert!(!ed.document().elements[1].common().hidden);
        let a = available(&ed, &clip, Some(1));
        assert!(a.locked && !a.hidden && a.at_top && !a.at_bottom && !a.can_paste);
        assert!(perform(&mut ed, &mut clip, &mut sel, Action::ToggleLock));
        assert!(perform(&mut ed, &mut clip, &mut sel, Action::ToggleHide));
        assert!(ed.document().elements[1].common().hidden);
    }
}
