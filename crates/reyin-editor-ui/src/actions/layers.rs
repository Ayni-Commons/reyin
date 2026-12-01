//! Layer and clipboard commands for the selected element: copy, cut, paste,
//! duplicate, delete and reorder. They update the selection and clipboard the
//! same way the pre-split actions did; layer commands are added here.

use crate::actions::Clip;
use crate::canvas::selection::Selection;
use reyin_editor_core::{Command, Editor, LayerMove};

/// Whether the layer at index is locked (read-only, D-06): no move, rename,
/// hide, duplicate or delete until it is unlocked.
pub(crate) fn locked(ed: &Editor, index: usize) -> bool {
    ed.document()
        .elements
        .get(index)
        .is_some_and(|el| el.common().locked)
}

/// Copy the element at index into the clipboard.
pub(crate) fn copy(ed: &mut Editor, clip: &mut Clip, index: usize) -> bool {
    if let Ok(el) = ed.copy_element(index) {
        *clip = Clip {
            element: Some(el),
            pastes: 0,
        };
    }
    false
}

/// Cut the element at index: it goes to the clipboard and leaves the label.
pub(crate) fn cut(ed: &mut Editor, clip: &mut Clip, sel: &mut Option<usize>, index: usize) -> bool {
    if locked(ed, index) {
        return false;
    }
    match ed.cut_element(index) {
        Ok(el) => {
            *clip = Clip {
                element: Some(el),
                pastes: 0,
            };
            *sel = None;
            true
        }
        Err(_) => false,
    }
}

/// Paste the clipboard on top of the stack, a little further each time, and
/// select the new element.
pub(crate) fn paste(ed: &mut Editor, clip: &mut Clip, sel: &mut Option<usize>) -> bool {
    let Some(el) = clip.element.clone() else {
        return false;
    };
    clip.pastes += 1;
    match ed.paste_element(&el, clip.pastes) {
        Ok(i) => {
            crate::fit::keep_inside(ed, i);
            *sel = Some(i);
            true
        }
        Err(_) => false,
    }
}

/// Duplicate the element at index (2 mm offset, new id) and select the copy.
pub(crate) fn duplicate(ed: &mut Editor, sel: &mut Option<usize>, index: usize) -> bool {
    if locked(ed, index) {
        return false;
    }
    match ed.duplicate(index) {
        Ok(n) => {
            crate::fit::keep_inside(ed, n);
            *sel = Some(n);
            true
        }
        Err(_) => false,
    }
}

/// Delete the element at index and clear the selection.
pub(crate) fn delete(ed: &mut Editor, sel: &mut Option<usize>, index: usize) -> bool {
    if locked(ed, index) {
        return false;
    }
    let ok = ed.delete_element(index).is_ok();
    *sel = None;
    ok
}

/// Move the element at index within the stack and follow it with the selection.
pub(crate) fn reorder(
    ed: &mut Editor,
    sel: &mut Option<usize>,
    index: usize,
    to: LayerMove,
) -> bool {
    if locked(ed, index) {
        return false;
    }
    match ed.move_layer(index, to) {
        Ok(n) => {
            *sel = Some(n);
            n != index
        }
        Err(_) => false,
    }
}

/// Move the layer at `from` to the final index `to` (drag and drop). The
/// selection follows the same layers. A locked layer is never moved.
pub(crate) fn reorder_to(ed: &mut Editor, sel: &mut Selection, from: usize, to: usize) -> bool {
    let len = ed.document().elements.len();
    if from >= len || to >= len || from == to || locked(ed, from) {
        return false;
    }
    if ed.apply(Command::Reorder { from, to }).is_err() {
        return false;
    }
    sel.remap_reorder(from, to);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor() -> Editor {
        let mut ed = Editor::new(crate::test_label_document(40_000, 40_000));
        ed.delete_element(1).ok();
        ed.delete_element(0).ok();
        for kind in [crate::palette::Kind::Text, crate::palette::Kind::Rect] {
            crate::palette::add(&mut ed, kind).expect("add");
        }
        ed
    }

    #[test]
    fn drag_reorder_moves_the_layer_and_follows_it_with_the_selection() {
        let mut ed = editor();
        let mut sel = Selection::single(0);
        assert!(reorder_to(&mut ed, &mut sel, 0, 1));
        assert_eq!(sel.primary(), Some(1), "the moved layer stays selected");
        assert_eq!(ed.document().elements[1].common().id, "text");
        ed.undo();
        assert_eq!(ed.document().elements[0].common().id, "text");
    }

    #[test]
    fn a_locked_layer_is_read_only() {
        let mut ed = editor();
        ed.apply(Command::PatchElement {
            index: 0,
            patch: reyin_editor_core::ElementPatch::Locked { locked: true },
        })
        .expect("lock");
        let mut sel = Some(0usize);
        assert!(
            !reorder_to(&mut ed, &mut Selection::single(0), 0, 1),
            "no drag move"
        );
        assert!(!delete(&mut ed, &mut sel, 0), "no delete");
        assert!(!duplicate(&mut ed, &mut sel, 0), "no duplicate");
        assert_eq!(ed.document().elements.len(), 2);
        assert!(locked(&ed, 0));
    }

    #[test]
    fn selection_mapping_covers_moves_up_and_down() {
        let mut ed = editor();
        let mut sel = Selection::single(1);
        assert!(reorder_to(&mut ed, &mut sel, 1, 0));
        assert_eq!(sel.primary(), Some(0), "the moved layer is followed");
        assert!(reorder_to(&mut ed, &mut sel, 0, 1));
        assert_eq!(sel.primary(), Some(1));
    }

    #[test]
    fn drag_reorder_remaps_secondary_selection_while_the_primary_stays_put() {
        let mut ed = editor();
        crate::palette::add(&mut ed, crate::palette::Kind::Ellipse).expect("add");
        let mut sel = Selection::single(1);
        sel.add(0);

        assert!(reorder_to(&mut ed, &mut sel, 2, 1));
        assert_eq!(sel.primary(), Some(0));
        assert_eq!(sel.indices(), [0, 2]);
        assert_eq!(ed.document().elements[2].common().id, "rect");
        assert!(reorder_to(&mut ed, &mut sel, 1, 2));
        assert_eq!(sel.indices(), [0, 1]);
    }

    #[test]
    fn reorder_keeps_off_label_geometry_and_records_only_the_stack_move() {
        let mut ed = editor();
        let mut frame = ed.document().elements[0].common().frame;
        frame.x = reyin_model::units::Um(-2_000);
        ed.set_frame(0, frame).expect("position layer");
        let mut sel = Some(0);

        assert!(!reorder(&mut ed, &mut sel, 0, LayerMove::ToBack));
        assert_eq!(ed.document().elements[0].common().frame, frame);
        assert!(reorder(&mut ed, &mut sel, 0, LayerMove::ToFront));
        assert_eq!(ed.document().elements[1].common().frame, frame);
        assert!(matches!(
            ed.undo(),
            Some(Command::Reorder { from: 0, to: 1 })
        ));
        assert_eq!(ed.document().elements[0].common().frame, frame);
    }
}
