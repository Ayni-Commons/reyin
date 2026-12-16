//! Canvas commands: selection, nudge, clipboard, alignment, distribution and
//! quarter-turn rotation. The pure editor operations live here so the canvas,
//! context menu and keyboard all call the same code; the UI only decides which
//! indices are selected.

use crate::canvas::geometry::{FramePx, footprint_px, px_to_um};
use crate::canvas::selection::CanvasClipboard;
use reyin_editor_core::{Command, EditError, Editor};
use reyin_model::geometry::{Rect, Rotation};
use reyin_model::label::Element as LabelElement;
use reyin_model::units::Um;

/// A horizontal/vertical alignment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Align {
    /// Align left edges.
    Left,
    /// Align horizontal centres.
    Centre,
    /// Align right edges.
    Right,
    /// Align top edges.
    Top,
    /// Align vertical centres.
    Middle,
    /// Align bottom edges.
    Bottom,
}

/// Equal spacing of three or more elements.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Distribute {
    /// Equal horizontal gaps.
    Horizontal,
    /// Equal vertical gaps.
    Vertical,
}

/// Move the element at index by (dx, dy) micrometres, stopping at the margin. A locked element
/// does not move (the editor refuses it); the return value says whether it changed.
pub(crate) fn nudge(ed: &mut Editor, index: usize, dx: i32, dy: i32) -> bool {
    let (dx, dy) = crate::safe_area::stop_at_margin(ed.document(), &[index], dx, dy);
    ed.nudge_element(index, dx, dy).is_ok()
}

/// Clear the selection (Escape). Returns whether the label changed, which it
/// never does: selection is not a document change.
pub(crate) fn clear_selection(sel: &mut Option<usize>) -> bool {
    *sel = None;
    false
}

/// Move every selected, unlocked element by (dx, dy) micrometres; the selection stops at the
/// margin as one.
pub(crate) fn nudge_selection(ed: &mut Editor, indices: &[usize], dx: i32, dy: i32) -> bool {
    let (dx, dy) = crate::safe_area::stop_at_margin(ed.document(), indices, dx, dy);
    let mut changed = false;
    for index in indices {
        if ed.nudge_element(*index, dx, dy).unwrap_or(false) {
            changed = true;
        }
    }
    changed
}

/// Delete every selected element. Indices are removed from the back so the
/// remaining ones stay valid.
pub(crate) fn delete_selection(ed: &mut Editor, indices: &[usize]) -> bool {
    let mut changed = false;
    let mut sorted = indices.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    for index in sorted.into_iter().rev() {
        let locked = ed
            .document()
            .elements
            .get(index)
            .is_some_and(|element| element.common().locked);
        if !locked && ed.delete_element(index).is_ok() {
            changed = true;
        }
    }
    changed
}

/// Copy the selected elements into the canvas clipboard.
pub(crate) fn copy_selection(ed: &Editor, indices: &[usize], clip: &mut CanvasClipboard) -> bool {
    let mut copies: Vec<LabelElement> = Vec::new();
    for index in sorted_indices(indices) {
        if let Ok(element) = ed.copy_element(index) {
            copies.push(element);
        }
    }
    if copies.is_empty() {
        return false;
    }
    clip.set(copies);
    clip.images = ed.document().meta.images.clone();
    true
}

/// Cut the selected, unlocked elements: copy them, then remove them from the
/// label. Locked elements are left where they are.
pub(crate) fn cut_selection(
    ed: &mut Editor,
    indices: &[usize],
    clip: &mut CanvasClipboard,
) -> bool {
    let unlocked: Vec<usize> = sorted_indices(indices)
        .into_iter()
        .filter(|index| {
            ed.document()
                .elements
                .get(*index)
                .is_some_and(|element| !element.common().locked)
        })
        .collect();
    if !copy_selection(ed, &unlocked, clip) {
        return false;
    }
    delete_selection(ed, &unlocked)
}

/// Paste the clipboard on top of the stack, with a new id and paste offset per
/// element. Returns the new indices.
pub(crate) fn paste_selection(ed: &mut Editor, clip: &mut CanvasClipboard) -> Vec<usize> {
    if clip.is_empty() {
        return Vec::new();
    }
    let pastes = clip.pastes.saturating_add(1);
    // The copies land inside the margins as a group, so their layout is kept.
    let offset = reyin_editor_core::PASTE_OFFSET_UM
        .saturating_mul(i32::try_from(pastes).unwrap_or(i32::MAX));
    let copies = crate::safe_area::placed_together(ed.document(), &clip.elements, offset);
    if !clip.images.is_empty() {
        let mut document = ed.document().clone();
        reyin_editor_core::store::prune_embedded_images(&mut document);
        let assets = std::sync::Arc::make_mut(&mut document.meta.images);
        for element in &clip.elements {
            copy_image_refs(element, &clip.images, assets);
        }
        if document.meta.images != ed.document().meta.images {
            use reyin_model::label::{EMBEDDED_IMAGE_SCHEMA_VERSION, decode_embedded_images};
            if decode_embedded_images(&document.meta.images).is_err() {
                return Vec::new();
            }
            document.schema_version = document.schema_version.max(EMBEDDED_IMAGE_SCHEMA_VERSION);
            let mut working = Editor::new(document);
            let mut indices = Vec::new();
            for element in &copies {
                let Ok(index) = working.paste_element(element, pastes) else {
                    return Vec::new();
                };
                crate::fit::keep_inside(&mut working, index);
                indices.push(index);
            }
            if ed.apply_image_edit(working.document().clone()).is_ok() {
                clip.pastes = pastes;
                return indices;
            }
            return Vec::new();
        }
    }
    let mut indices = Vec::new();
    for element in copies {
        match ed.paste_element(&element, pastes) {
            Ok(index) => {
                crate::fit::keep_inside(ed, index);
                indices.push(index);
            }
            Err(EditError::IndexOutOfBounds { .. }) => break,
            Err(_) => break,
        }
    }
    if !indices.is_empty() {
        clip.pastes = pastes;
    }
    indices.sort_unstable();
    indices
}

fn copy_image_refs(
    element: &LabelElement,
    source: &std::collections::BTreeMap<String, String>,
    target: &mut std::collections::BTreeMap<String, String>,
) {
    match element {
        LabelElement::Image(image) => {
            if let Some(bytes) = source.get(&image.source) {
                target
                    .entry(image.source.clone())
                    .or_insert_with(|| bytes.clone());
            }
        }
        LabelElement::Qr(qr) => {
            if let Some(logo) = &qr.logo
                && let Some(bytes) = source.get(logo)
            {
                target.entry(logo.clone()).or_insert_with(|| bytes.clone());
            }
        }
        LabelElement::Group(group) => {
            for child in &group.children {
                copy_image_refs(child, source, target);
            }
        }
        _ => {}
    }
}

/// Duplicate selected unlocked elements just above their originals, with fresh
/// ids and the usual 2 mm offset. Returns the new indices.
pub(crate) fn duplicate_selection(ed: &mut Editor, indices: &[usize]) -> Vec<usize> {
    let mut new_indices = Vec::new();
    // From the top down, so inserting a copy never shifts a lower original.
    for index in sorted_indices(indices).into_iter().rev() {
        if ed
            .document()
            .elements
            .get(index)
            .is_some_and(|element| !element.common().locked)
            && let Ok(new_index) = ed.duplicate(index)
        {
            crate::fit::keep_inside(ed, new_index);
            new_indices.push(new_index);
        }
    }
    // Each lower copy inserted after a higher one shifted its index by one.
    new_indices.reverse();
    for (shift, index) in new_indices.iter_mut().enumerate() {
        *index += shift;
    }
    new_indices
}

/// Turn the element to `rotation`, keeping it inside the margins: `Ok(false)` when it is missing,
/// locked or already turned that way, `Err` when it would be too big to fit once turned.
pub(crate) fn turn(
    ed: &mut Editor,
    index: usize,
    rotation: Rotation,
) -> Result<bool, &'static str> {
    let Some(element) = ed.document().elements.get(index) else {
        return Ok(false);
    };
    if element.common().locked || element.common().rotation == rotation {
        return Ok(false);
    }
    let element = crate::safe_area::turned(ed.document(), element, rotation)?;
    Ok(ed.apply(Command::UpdateElement { index, element }).is_ok())
}

#[cfg(test)]
/// Rotate the element to `rotation`; false when it is missing, unchanged or too big to turn.
pub(crate) fn rotate_element(ed: &mut Editor, index: usize, rotation: Rotation) -> bool {
    turn(ed, index, rotation).unwrap_or(false)
}

/// The rotation of the element at `index`, if it exists.
pub(crate) fn rotation_of(ed: &Editor, index: usize) -> Option<Rotation> {
    ed.document()
        .elements
        .get(index)
        .map(|element| element.common().rotation)
}

/// Align the selected elements: against the selection's bounds when several are
/// selected, or against the label when one is. Locked elements do not move.
pub(crate) fn align_selection(ed: &mut Editor, indices: &[usize], align: Align) -> bool {
    let len = ed.document().elements.len();
    let selected: Vec<usize> = sorted_indices(indices)
        .into_iter()
        .filter(|index| *index < len)
        .collect();
    if selected.is_empty() {
        return false;
    }
    // The physical footprint (after a quarter turn) is what the user sees, so
    // align against footprints and translate the model frame by the resulting
    // delta; rotation never changes an element's centre.
    let reference = if selected.len() >= 2 {
        match selected
            .iter()
            .filter_map(|index| ed.document().elements.get(*index))
            .map(footprint_px)
            .reduce(FramePx::union)
        {
            Some(bounds) => bounds,
            None => return false,
        }
    } else {
        FramePx::from_rect(align_area(ed))
    };
    let mut changed = false;
    for index in selected {
        let Some(element) = ed.document().elements.get(index) else {
            continue;
        };
        if element.common().locked {
            continue;
        }
        let frame = element.common().frame;
        let footprint = footprint_px(element);
        let (dx, dy) = match align {
            Align::Left => (reference.left() - footprint.left(), 0.0),
            Align::Centre => (reference.center_x() - footprint.center_x(), 0.0),
            Align::Right => (reference.right() - footprint.right(), 0.0),
            Align::Top => (0.0, reference.top() - footprint.top()),
            Align::Middle => (0.0, reference.center_y() - footprint.center_y()),
            Align::Bottom => (0.0, reference.bottom() - footprint.bottom()),
        };
        let mut next = frame;
        next.x = Um(frame.x.0.saturating_add(px_to_um(dx).0));
        next.y = Um(frame.y.0.saturating_add(px_to_um(dy).0));
        next = crate::safe_area::slide_frame(ed.document(), element, next);
        if next != frame && ed.set_frame(index, next).is_ok() {
            changed = true;
        }
    }
    changed
}

/// Space three or more selected elements evenly between the first and last
/// (after sorting by centre). Locked elements are left in place.
pub(crate) fn distribute_selection(ed: &mut Editor, indices: &[usize], axis: Distribute) -> bool {
    let len = ed.document().elements.len();
    let mut items: Vec<(usize, f64)> = sorted_indices(indices)
        .into_iter()
        .filter(|index| *index < len)
        .filter_map(|index| {
            let element = ed.document().elements.get(index)?;
            if element.common().locked {
                return None;
            }
            let footprint = footprint_px(element);
            let center = match axis {
                Distribute::Horizontal => footprint.center_x(),
                Distribute::Vertical => footprint.center_y(),
            };
            Some((index, center))
        })
        .collect();
    if items.len() < 3 {
        return false;
    }
    items.sort_by(|a, b| a.1.total_cmp(&b.1));
    let first = items[0].1;
    let last = items[items.len() - 1].1;
    let step = (last - first) / (items.len() - 1) as f64;
    let mut changed = false;
    for (position, (index, _)) in items.iter().enumerate().skip(1) {
        if position + 1 == items.len() {
            break;
        }
        let center = first + step * position as f64;
        let Some(element) = ed.document().elements.get(*index) else {
            continue;
        };
        let frame = element.common().frame;
        let footprint = footprint_px(element);
        let mut next = frame;
        match axis {
            Distribute::Horizontal => {
                next.x = Um(frame
                    .x
                    .0
                    .saturating_add(px_to_um(center - footprint.center_x()).0));
            }
            Distribute::Vertical => {
                next.y = Um(frame
                    .y
                    .0
                    .saturating_add(px_to_um(center - footprint.center_y()).0));
            }
        }
        next = crate::safe_area::slide_frame(ed.document(), element, next);
        if next != frame && ed.set_frame(*index, next).is_ok() {
            changed = true;
        }
    }
    changed
}

/// Whether at least one of the indices addresses an unlocked element.
pub(crate) fn can_modify_selection(ed: &Editor, indices: &[usize]) -> bool {
    indices.iter().any(|index| {
        ed.document()
            .elements
            .get(*index)
            .is_some_and(|element| !element.common().locked)
    })
}

/// What a single element aligns to: the safe area (a continuous label is as deep as it is wide).
fn align_area(ed: &Editor) -> Rect {
    let doc = ed.document();
    let mut area = crate::safe_area::area_of(doc);
    if doc.media.size.length.is_none() {
        area.h = Um((doc.media.size.width.0 - 2 * area.y.0).max(1));
    }
    area
}

/// Unique, ascending indices.
fn sorted_indices(indices: &[usize]) -> Vec<usize> {
    let mut sorted = indices.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    sorted
}

/// A clipboard/delete command that works on a multi-selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CanvasAction {
    /// Copy the selected elements.
    Copy,
    /// Copy and remove the selected unlocked elements.
    Cut,
    /// Paste the canvas clipboard.
    Paste,
    /// Duplicate the selected elements.
    Duplicate,
    /// Delete the selected unlocked elements.
    Delete,
}

/// What a canvas clipboard/delete command did. The caller updates the shell's
/// selected signal and the shared selection from it.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct CanvasOutcome {
    /// The label changed.
    pub(crate) changed: bool,
    /// The new selection after paste/duplicate, when it changed.
    pub(crate) selection: Option<Vec<usize>>,
    /// Cut/delete removed everything selected.
    pub(crate) clear_selection: bool,
}

/// Run copy/cut/paste/duplicate/delete on a selection. This is the one command
/// model used by the menu bar, the canvas keyboard and the context menu, so a
/// multi-selection behaves the same on every path.
pub(crate) fn perform_selection(
    ed: &mut Editor,
    clip: &mut CanvasClipboard,
    indices: &[usize],
    action: CanvasAction,
) -> CanvasOutcome {
    match action {
        CanvasAction::Copy => {
            // The label does not change; the clipboard does.
            copy_selection(ed, indices, clip);
            CanvasOutcome::default()
        }
        CanvasAction::Cut => {
            let changed = cut_selection(ed, indices, clip);
            CanvasOutcome {
                changed,
                clear_selection: changed,
                ..CanvasOutcome::default()
            }
        }
        CanvasAction::Paste => {
            let pasted = paste_selection(ed, clip);
            CanvasOutcome {
                changed: !pasted.is_empty(),
                selection: (!pasted.is_empty()).then_some(pasted),
                ..CanvasOutcome::default()
            }
        }
        CanvasAction::Duplicate => {
            let duplicated = duplicate_selection(ed, indices);
            CanvasOutcome {
                changed: !duplicated.is_empty(),
                selection: (!duplicated.is_empty()).then_some(duplicated),
                ..CanvasOutcome::default()
            }
        }
        CanvasAction::Delete => {
            let changed = delete_selection(ed, indices);
            CanvasOutcome {
                changed,
                clear_selection: changed,
                ..CanvasOutcome::default()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::geometry::um_to_px;
    use reyin_editor_core::ElementPatch;

    fn rect(id: &str, x: i32, y: i32, w: i32, h: i32) -> LabelElement {
        serde_json::from_value(serde_json::json!({
            "type": "rect", "id": id,
            "frame": {"x": x, "y": y, "w": w, "h": h}, "strokeUm": 300
        }))
        .expect("rect parses")
    }

    fn editor() -> Editor {
        let mut ed = Editor::new(crate::test_label_document(60_000, 40_000));
        for index in (0..ed.document().elements.len()).rev() {
            ed.delete_element(index).expect("clear the test label");
        }
        for (index, element) in [
            rect("a", 0, 0, 10_000, 5_000),
            rect("b", 20_000, 10_000, 10_000, 5_000),
            rect("c", 40_000, 20_000, 10_000, 5_000),
        ]
        .into_iter()
        .enumerate()
        {
            ed.apply(Command::AddElement { element, index })
                .expect("add");
        }
        ed
    }

    fn ids(ed: &Editor) -> Vec<String> {
        ed.document()
            .elements
            .iter()
            .map(|element| element.common().id.clone())
            .collect()
    }

    fn frame(ed: &Editor, index: usize) -> Rect {
        ed.document().elements[index].common().frame
    }

    fn set_locked(ed: &mut Editor, index: usize, locked: bool) {
        ed.apply(Command::PatchElement {
            index,
            patch: ElementPatch::Locked { locked },
        })
        .expect("patch lock");
    }

    #[test]
    fn multi_nudge_moves_every_unlocked_selected_element() {
        let mut ed = editor();
        set_locked(&mut ed, 1, true);
        assert!(nudge_selection(&mut ed, &[0, 1, 2], 1_000, 500));
        assert_eq!(frame(&ed, 0).x.0, 1_000);
        assert_eq!(frame(&ed, 0).y.0, 500);
        assert_eq!(frame(&ed, 1).x.0, 20_000, "locked stays put");
        assert_eq!(frame(&ed, 2).x.0, 41_000);
        assert!(!nudge_selection(&mut ed, &[1], 1_000, 1_000));
        assert!(!nudge_selection(&mut ed, &[99], 1_000, 1_000));
    }

    #[test]
    fn copy_cut_paste_and_duplicate_work_on_a_multi_selection() {
        let mut ed = editor();
        let mut clip = CanvasClipboard::default();
        assert!(copy_selection(&ed, &[0, 2], &mut clip));
        assert_eq!(clip.elements.len(), 2);
        assert_eq!(ids(&ed), ["a", "b", "c"], "copy changes nothing");
        assert!(cut_selection(&mut ed, &[0, 2], &mut clip));
        assert_eq!(ids(&ed), ["b"]);
        let pasted = paste_selection(&mut ed, &mut clip);
        assert_eq!(pasted.len(), 2);
        assert_eq!(ids(&ed).len(), 3);
        assert_eq!(ids(&ed)[0], "b");
        // Pasting again offsets another 2 mm and gives fresh ids.
        let before: Vec<String> = ids(&ed);
        let pasted = paste_selection(&mut ed, &mut clip);
        assert_eq!(pasted.len(), 2);
        let after = ids(&ed);
        assert!(after.starts_with(&before));
        assert_eq!(after.len(), 5);
        assert_eq!(clip.pastes, 2);
        // Duplicating two originals adds two copies above their originals.
        let duplicated = duplicate_selection(&mut ed, &[0, 1]);
        assert_eq!(duplicated.len(), 2);
        assert_eq!(ids(&ed).len(), 7);
    }

    #[test]
    fn delete_removes_from_the_back_and_keeps_ids_stable() {
        let mut ed = editor();
        assert!(delete_selection(&mut ed, &[0, 2]));
        assert_eq!(ids(&ed), ["b"]);
        assert!(!delete_selection(&mut ed, &[5, 6]), "out of range");
        assert!(delete_selection(&mut ed, &[0]));
        assert!(ids(&ed).is_empty());
        assert!(!delete_selection(&mut ed, &[]));
    }

    #[test]
    fn duplicate_selects_the_new_unlocked_copies_at_their_final_indices() {
        let mut ed = editor();
        set_locked(&mut ed, 1, true);
        let mut clip = CanvasClipboard::default();

        let locked = perform_selection(&mut ed, &mut clip, &[1], CanvasAction::Duplicate);
        assert_eq!(locked, CanvasOutcome::default());

        let outcome = perform_selection(
            &mut ed,
            &mut clip,
            &[2, 1, 0, 0, 99],
            CanvasAction::Duplicate,
        );
        assert!(outcome.changed);
        assert_eq!(outcome.selection, Some(vec![1, 4]));
        assert_eq!(ids(&ed), ["a", "a-2", "b", "c", "c-2"]);
        assert!(ed.document().elements[2].common().locked);
    }

    #[test]
    fn alignment_uses_the_selection_bounds_or_the_label() {
        // Left: the union's left edge is 0, which is past the 3 mm margin, so they stop there.
        let mut ed = editor();
        assert!(align_selection(&mut ed, &[0, 1, 2], Align::Left));
        for index in 0..3 {
            assert_eq!(frame(&ed, index).x.0, 3_000);
        }
        // Right: the union's right edge is 50_000, so every left edge becomes
        // 40_000 (the frames are 10 mm wide).
        let mut ed = editor();
        assert!(align_selection(&mut ed, &[0, 1, 2], Align::Right));
        for index in 0..3 {
            assert_eq!(frame(&ed, index).x.0, 40_000);
        }
        // A single element aligns against the label (60 mm wide).
        assert!(align_selection(&mut ed, &[0], Align::Right));
        assert_eq!(
            frame(&ed, 0).x.0,
            47_000,
            "the right margin, not the label edge"
        );
        assert!(align_selection(&mut ed, &[0], Align::Middle));
        assert_eq!(frame(&ed, 0).y.0, 17_500);
        // Locked elements do not move.
        set_locked(&mut ed, 1, true);
        let before = frame(&ed, 1);
        assert!(align_selection(&mut ed, &[1, 2], Align::Top));
        assert_eq!(frame(&ed, 1), before);
        assert!(!align_selection(&mut ed, &[], Align::Left));
    }

    #[test]
    fn distribution_spaces_centres_evenly_and_needs_three() {
        let mut ed = editor();
        assert!(!distribute_selection(
            &mut ed,
            &[0, 1],
            Distribute::Horizontal
        ));
        // Spread the three elements then distribute them again.
        for (index, x) in [(0, 0), (1, 2_000), (2, 50_000)] {
            let mut f = frame(&ed, index);
            f.x = Um(x);
            ed.set_frame(index, f).expect("spread");
        }
        assert!(distribute_selection(
            &mut ed,
            &[0, 1, 2],
            Distribute::Horizontal
        ));
        let centers: Vec<f64> = (0..3)
            .map(|i| {
                let f = frame(&ed, i);
                um_to_px(f.x) + um_to_px(f.w) / 2.0
            })
            .collect();
        let first_gap = centers[1] - centers[0];
        let last_gap = centers[2] - centers[1];
        assert!((first_gap - last_gap).abs() < 1.0, "{centers:?}");
        // The vertical axis works the same way: spread them first so the middle
        // element must move.
        for (index, y) in [(0, 0), (1, 3_000), (2, 30_000)] {
            let mut f = frame(&ed, index);
            f.y = Um(y);
            ed.set_frame(index, f).expect("spread vertically");
        }
        assert!(distribute_selection(
            &mut ed,
            &[0, 1, 2],
            Distribute::Vertical
        ));
    }

    #[test]
    fn locked_elements_are_not_deleted_cut_or_rotated() {
        let mut ed = editor();
        set_locked(&mut ed, 0, true);
        assert!(!delete_selection(&mut ed, &[0]));
        assert_eq!(ids(&ed), ["a", "b", "c"]);
        let mut clip = CanvasClipboard::default();
        assert!(!cut_selection(&mut ed, &[0], &mut clip));
        assert_eq!(ids(&ed), ["a", "b", "c"]);
        assert_eq!(rotation_of(&ed, 0), Some(Rotation::R0));
        assert!(!rotate_element(&mut ed, 0, Rotation::R90));
        // The unlocked members still go through.
        assert!(cut_selection(&mut ed, &[0, 1], &mut clip));
        assert_eq!(clip.elements.len(), 1, "only the unlocked element is cut");
        assert_eq!(ids(&ed), ["a", "c"]);
    }

    #[test]
    fn one_command_model_covers_multi_copy_paste_duplicate_and_delete() {
        let mut ed = editor();
        let mut clip = CanvasClipboard::default();
        let copied = perform_selection(&mut ed, &mut clip, &[0, 2], CanvasAction::Copy);
        assert!(!copied.changed, "copy does not change the label");
        assert_eq!(clip.elements.len(), 2);
        let pasted = perform_selection(&mut ed, &mut clip, &[], CanvasAction::Paste);
        assert!(pasted.changed);
        assert_eq!(pasted.selection.as_ref().map(Vec::len), Some(2));
        let duplicated = perform_selection(&mut ed, &mut clip, &[0, 1], CanvasAction::Duplicate);
        assert!(duplicated.changed);
        assert_eq!(duplicated.selection.as_ref().map(Vec::len), Some(2));
        let deleted = perform_selection(&mut ed, &mut clip, &[0, 2], CanvasAction::Delete);
        assert!(deleted.changed && deleted.clear_selection);
        let cut = perform_selection(&mut ed, &mut clip, &[0], CanvasAction::Cut);
        assert!(cut.changed && cut.clear_selection);
    }

    #[test]
    fn alignment_uses_the_rotated_physical_footprint() {
        use crate::canvas::geometry::footprint_px;
        let mut ed = Editor::new(crate::test_label_document(60_000, 40_000));
        for index in (0..ed.document().elements.len()).rev() {
            ed.delete_element(index).expect("clear");
        }
        let element: LabelElement = serde_json::from_value(serde_json::json!({
            "type": "rect", "id": "r", "rotation": 90,
            "frame": {"x": 10000, "y": 20000, "w": 20000, "h": 5000}, "strokeUm": 300
        }))
        .expect("rotated rect");
        ed.apply(Command::AddElement { element, index: 0 })
            .expect("add");
        assert!(align_selection(&mut ed, &[0], Align::Left));
        let footprint = footprint_px(&ed.document().elements[0]);
        let margin = um_to_px(Um(3_000));
        assert!((footprint.left() - margin).abs() < 2.0, "{footprint:?}");
        assert!(align_selection(&mut ed, &[0], Align::Right));
        let footprint = footprint_px(&ed.document().elements[0]);
        assert!((footprint.right() - (um_to_px(Um(60_000)) - margin)).abs() < 3.0);
    }

    #[test]
    fn a_locked_only_selection_is_not_modifiable() {
        let mut ed = editor();
        set_locked(&mut ed, 0, true);
        assert!(!can_modify_selection(&ed, &[0]));
        assert!(
            can_modify_selection(&ed, &[0, 1]),
            "one unlocked member is enough"
        );
        assert!(can_modify_selection(&ed, &[1]));
        assert!(!can_modify_selection(&ed, &[]));
    }

    #[test]
    fn rotation_round_trips_and_undoes() {
        let mut ed = editor();
        assert_eq!(rotation_of(&ed, 0), Some(Rotation::R0));
        assert!(rotate_element(&mut ed, 0, Rotation::R90));
        assert_eq!(rotation_of(&ed, 0), Some(Rotation::R90));
        assert!(!rotate_element(&mut ed, 0, Rotation::R90), "no-op");
        assert!(!rotate_element(&mut ed, 99, Rotation::R90));
        ed.undo();
        assert_eq!(rotation_of(&ed, 0), Some(Rotation::R0));
    }
}
