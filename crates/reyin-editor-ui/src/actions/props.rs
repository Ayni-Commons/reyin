//! Element property commands (lock, hide, arrange) shared by the Inspector,
//! the layer rows, the menus and the keyboard. The Inspector adds the field/arrange
//! commands here; the action registry itself belongs to the shell (a change there
//! is a follow-up).

use crate::actions::layers::locked;
use reyin_editor_core::{Command, Editor, ElementPatch};
use reyin_model::geometry::Rect;

/// Which edge or centre a multi-selection aligns to.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Align {
    /// Left edges to the selection's left edge.
    Left,
    /// Horizontal centres to the selection's horizontal centre.
    CenterH,
    /// Right edges to the selection's right edge.
    Right,
    /// Top edges to the selection's top edge.
    Top,
    /// Vertical centres to the selection's vertical centre.
    CenterV,
    /// Bottom edges to the selection's bottom edge.
    Bottom,
}

/// Set the element's locked flag; a locked element does not move on the canvas.
pub(crate) fn set_locked(ed: &mut Editor, index: usize, locked: bool) -> bool {
    ed.apply(Command::PatchElement {
        index,
        patch: ElementPatch::Locked { locked },
    })
    .is_ok()
}

/// Set the element's hidden flag; a hidden element is not printed. A locked
/// element is read-only (D-06), so it can be neither hidden nor shown.
pub(crate) fn set_hidden(ed: &mut Editor, index: usize, hidden: bool) -> bool {
    if locked(ed, index) {
        return false;
    }
    ed.apply(Command::PatchElement {
        index,
        patch: ElementPatch::Hidden { hidden },
    })
    .is_ok()
}

/// Flip the element's locked flag.
pub(crate) fn toggle_locked(ed: &mut Editor, index: usize) -> bool {
    let locked = ed.document().elements[index].common().locked;
    set_locked(ed, index, !locked)
}

/// Flip the element's hidden flag; refused while the element is locked.
pub(crate) fn toggle_hidden(ed: &mut Editor, index: usize) -> bool {
    if locked(ed, index) {
        return false;
    }
    let hidden = ed.document().elements[index].common().hidden;
    set_hidden(ed, index, !hidden)
}

/// The valid, de-duplicated, sorted indices of a selection.
fn clean_indices(ed: &Editor, indices: &[usize]) -> Vec<usize> {
    let len = ed.document().elements.len();
    let mut v: Vec<usize> = indices.iter().copied().filter(|i| *i < len).collect();
    v.sort_unstable();
    v.dedup();
    v
}

/// Lock or unlock every element in the selection.
pub(crate) fn set_locked_all(
    ed: &mut Editor,
    indices: &[usize],
    locked: bool,
) -> Result<usize, String> {
    let indices = clean_indices(ed, indices);
    if indices.is_empty() {
        return Err("nothing is selected".to_string());
    }
    let mut n = 0;
    for i in indices {
        if ed
            .apply(Command::PatchElement {
                index: i,
                patch: ElementPatch::Locked { locked },
            })
            .is_ok()
        {
            n += 1;
        }
    }
    Ok(n)
}

/// Hide or show every element in the selection.
pub(crate) fn set_hidden_all(
    ed: &mut Editor,
    indices: &[usize],
    hidden: bool,
) -> Result<usize, String> {
    let indices = clean_indices(ed, indices);
    if indices.is_empty() {
        return Err("nothing is selected".to_string());
    }
    let mut n = 0;
    for i in indices {
        // A locked element is read-only (D-06): hide/show is refused for it,
        // matching set_hidden.
        if locked(ed, i) {
            continue;
        }
        if ed
            .apply(Command::PatchElement {
                index: i,
                patch: ElementPatch::Hidden { hidden },
            })
            .is_ok()
        {
            n += 1;
        }
    }
    if n == 0 {
        return Err("the selected layers are locked".to_string());
    }
    Ok(n)
}

fn clamp_x(frame: &mut Rect, label_w: i32) {
    let max = (label_w - frame.w.0).max(0);
    frame.x.0 = frame.x.0.clamp(0, max);
}

fn clamp_y(frame: &mut Rect, label_l: Option<i32>) {
    let max = label_l.map(|l| (l - frame.h.0).max(0)).unwrap_or(i32::MAX);
    frame.y.0 = frame.y.0.clamp(0, max);
}

/// Align the selected elements to their common left/centre/right/top/middle/bottom,
/// keeping every frame on the label. Returns how many frames moved.
pub(crate) fn align(ed: &mut Editor, indices: &[usize], align: Align) -> Result<usize, String> {
    let indices = clean_indices(ed, indices);
    if indices.len() < 2 {
        return Err("select at least two elements to align".to_string());
    }
    let frames: Vec<Rect> = indices
        .iter()
        .filter_map(|i| ed.document().elements.get(*i).map(|e| e.common().frame))
        .collect();
    let min_x = frames.iter().map(|f| f.x.0).min().unwrap_or(0);
    let max_r = frames.iter().map(|f| f.x.0 + f.w.0).max().unwrap_or(0);
    let min_y = frames.iter().map(|f| f.y.0).min().unwrap_or(0);
    let max_b = frames.iter().map(|f| f.y.0 + f.h.0).max().unwrap_or(0);
    let (label_w, label_l) = (
        ed.document().media.size.width.0,
        ed.document().media.size.length.map(|l| l.0),
    );
    let mut moved = 0;
    for (i, frame) in indices.iter().zip(frames.iter()) {
        let mut next = *frame;
        match align {
            Align::Left => next.x.0 = min_x,
            Align::CenterH => next.x.0 = (min_x + max_r) / 2 - next.w.0 / 2,
            Align::Right => next.x.0 = max_r - next.w.0,
            Align::Top => next.y.0 = min_y,
            Align::CenterV => next.y.0 = (min_y + max_b) / 2 - next.h.0 / 2,
            Align::Bottom => next.y.0 = max_b - next.h.0,
        }
        if next != *frame {
            clamp_x(&mut next, label_w);
            clamp_y(&mut next, label_l);
            ed.apply(Command::PatchElement {
                index: *i,
                patch: ElementPatch::Frame { frame: next },
            })
            .map_err(|e| e.to_string())?;
            moved += 1;
        }
    }
    Ok(moved)
}

/// Space the selected elements evenly between the first and last by centre
/// (horizontal) or middle (vertical). Returns how many frames moved.
pub(crate) fn distribute(
    ed: &mut Editor,
    indices: &[usize],
    horizontal: bool,
) -> Result<usize, String> {
    let indices = clean_indices(ed, indices);
    if indices.len() < 3 {
        return Err("select at least three elements to distribute".to_string());
    }
    let mut ordered: Vec<(usize, Rect)> = indices
        .iter()
        .filter_map(|i| {
            ed.document()
                .elements
                .get(*i)
                .map(|e| (*i, e.common().frame))
        })
        .collect();
    if horizontal {
        ordered.sort_by_key(|(_, f)| f.x.0 + f.w.0 / 2);
    } else {
        ordered.sort_by_key(|(_, f)| f.y.0 + f.h.0 / 2);
    }
    let first = ordered
        .first()
        .map(|(_, f)| f)
        .copied()
        .ok_or("nothing is selected")?;
    let last = ordered
        .last()
        .map(|(_, f)| f)
        .copied()
        .ok_or("nothing is selected")?;
    let (start, end) = if horizontal {
        (first.x.0 + first.w.0 / 2, last.x.0 + last.w.0 / 2)
    } else {
        (first.y.0 + first.h.0 / 2, last.y.0 + last.h.0 / 2)
    };
    let steps = ordered.len() - 1;
    let (label_w, label_l) = (
        ed.document().media.size.width.0,
        ed.document().media.size.length.map(|l| l.0),
    );
    let mut moved = 0;
    for (n, (i, frame)) in ordered.iter().enumerate() {
        if n == 0 || n == steps {
            continue;
        }
        let centre = start + (end - start) * n as i32 / steps as i32;
        let mut next = *frame;
        if horizontal {
            next.x.0 = centre - next.w.0 / 2;
        } else {
            next.y.0 = centre - next.h.0 / 2;
        }
        if next != *frame {
            clamp_x(&mut next, label_w);
            clamp_y(&mut next, label_l);
            ed.apply(Command::PatchElement {
                index: *i,
                patch: ElementPatch::Frame { frame: next },
            })
            .map_err(|e| e.to_string())?;
            moved += 1;
        }
    }
    Ok(moved)
}

/// Centre the selected elements on the label (horizontally or vertically).
pub(crate) fn center_on_label(
    ed: &mut Editor,
    indices: &[usize],
    horizontal: bool,
) -> Result<usize, String> {
    let indices = clean_indices(ed, indices);
    if indices.is_empty() {
        return Err("nothing is selected".to_string());
    }
    let (label_w, label_l) = (
        ed.document().media.size.width.0,
        ed.document().media.size.length.map(|l| l.0),
    );
    let mut moved = 0;
    for i in indices {
        let Some(frame) = ed.document().elements.get(i).map(|e| e.common().frame) else {
            continue;
        };
        let mut next = frame;
        if horizontal {
            next.x.0 = ((label_w - next.w.0) / 2).max(0);
        } else if let Some(l) = label_l {
            next.y.0 = ((l - next.h.0) / 2).max(0);
        } else {
            continue;
        }
        if next != frame {
            ed.apply(Command::PatchElement {
                index: i,
                patch: ElementPatch::Frame { frame: next },
            })
            .map_err(|e| e.to_string())?;
            moved += 1;
        }
    }
    Ok(moved)
}

/// Delete every selected element (highest index first so earlier ones do not
/// shift). Returns how many were removed.
pub(crate) fn delete_selected(ed: &mut Editor, indices: &[usize]) -> Result<usize, String> {
    let mut indices = clean_indices(ed, indices);
    if indices.is_empty() {
        return Err("nothing is selected".to_string());
    }
    indices.sort_unstable_by(|a, b| b.cmp(a));
    let mut n = 0;
    for i in indices {
        ed.apply(Command::RemoveElement { index: i })
            .map_err(|e| e.to_string())?;
        n += 1;
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two_texts() -> Editor {
        let ed = Editor::new(crate::test_label_document(100_000, 150_000));
        // test_label_document has two text elements at x 1000 and y 1000/8000.
        ed.document().elements.len();
        ed
    }

    #[test]
    fn lock_and_hide_are_patches_that_undo() {
        let mut ed = Editor::new(crate::test_label_document(40_000, 40_000));
        assert!(toggle_locked(&mut ed, 0));
        assert!(ed.document().elements[0].common().locked);
        // A locked element is read-only: hide is refused, not silently applied.
        assert!(!toggle_hidden(&mut ed, 0));
        assert!(!ed.document().elements[0].common().hidden);
        assert!(toggle_locked(&mut ed, 0));
        assert!(!ed.document().elements[0].common().locked);
        assert!(toggle_hidden(&mut ed, 0));
        assert!(ed.document().elements[0].common().hidden);
        assert!(ed.undo().is_some());
        assert!(!ed.document().elements[0].common().hidden);
    }

    #[test]
    fn align_left_moves_both_frames_to_the_left_edge() {
        let mut ed = two_texts();
        let mut moved = ed.document().elements[1].common().frame;
        moved.x = reyin_model::units::Um(5000);
        ed.set_frame(1, moved)
            .expect("move one element off the left edge");
        assert!(align(&mut ed, &[0, 1], Align::Left).expect("the test value is present") >= 1);
        let a = ed.document().elements[0].common().frame;
        let b = ed.document().elements[1].common().frame;
        assert_eq!(a.x, b.x);
        assert!(ed.undo().is_some());
    }

    #[test]
    fn distribute_needs_three_and_moves_the_middle() {
        let mut ed = two_texts();
        assert!(distribute(&mut ed, &[0, 1], true).is_err());
        // Give the second text a third element by duplicating it.
        let extra = ed.duplicate(1).expect("duplicate");
        assert!(distribute(&mut ed, &[0, 1, extra], true).expect("the test value is present") >= 1);
    }

    #[test]
    fn delete_selected_removes_highest_first_and_undo_restores() {
        let mut ed = two_texts();
        let before = ed.document().elements.len();
        assert_eq!(
            delete_selected(&mut ed, &[0, 1]).expect("the test value is present"),
            2
        );
        assert_eq!(ed.document().elements.len(), before - 2);
        assert!(ed.undo().is_some());
        assert!(ed.undo().is_some());
        assert_eq!(ed.document().elements.len(), before);
    }

    #[test]
    fn centre_on_label_puts_the_frame_in_the_middle() {
        let mut ed = two_texts();
        center_on_label(&mut ed, &[0], true).expect("the test value is present");
        let f = ed.document().elements[0].common().frame;
        let w = ed.document().media.size.width.0;
        assert_eq!(f.x.0, (w - f.w.0) / 2);
    }

    #[test]
    fn hidden_and_locked_apply_to_the_whole_selection() {
        let mut ed = two_texts();
        assert_eq!(
            set_locked_all(&mut ed, &[0, 1], true).expect("the test value is present"),
            2
        );
        assert!(ed.document().elements.iter().all(|e| e.common().locked));
        // A locked element is read-only, so hide/show is refused for the set.
        assert!(set_hidden_all(&mut ed, &[0, 1], true).is_err());
        assert_eq!(
            set_locked_all(&mut ed, &[0, 1], false).expect("the test value is present"),
            2
        );
        assert_eq!(
            set_hidden_all(&mut ed, &[0, 1], true).expect("the test value is present"),
            2
        );
        assert!(ed.document().elements.iter().all(|e| e.common().hidden));
    }

    #[test]
    fn a_locked_element_cannot_be_hidden_or_shown() {
        let mut ed = Editor::new(crate::test_label_document(40_000, 40_000));
        assert!(toggle_locked(&mut ed, 0));
        assert!(!toggle_hidden(&mut ed, 0), "hide is refused while locked");
        assert!(!ed.document().elements[0].common().hidden);
        assert!(!set_hidden(&mut ed, 0, true), "set_hidden is refused too");
        // Unlocking restores the normal behaviour.
        assert!(toggle_locked(&mut ed, 0));
        assert!(toggle_hidden(&mut ed, 0));
        assert!(ed.document().elements[0].common().hidden);
    }
}
