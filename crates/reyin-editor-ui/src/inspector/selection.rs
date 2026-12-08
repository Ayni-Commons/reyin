//! What the Inspector renders: the selected element indices and value helpers.
//!
//! The canvas owns the selection gesture (Shift-click, marquee); it publishes a
//! multi-selection here through `set_multi`. Until then the shell's single
//! `selected` signal is the selection, so the Inspector is complete for one
//! element and ready for many without another wiring change.

use dioxus::prelude::*;
use reyin_editor_core::Editor;
use reyin_model::geometry::Rect;
use reyin_model::label::Element as LabelElement;

/// A multi-selection published by the canvas or the layers panel.
/// Empty means "use the shell's single selection".
static MULTI: GlobalSignal<Vec<usize>> = Signal::global(Vec::new);

/// Publish a multi-selection from the canvas or layers package.
#[allow(dead_code)]
pub(crate) fn set_multi(indices: Vec<usize>) {
    *MULTI.write() = indices;
}

/// Drop the published multi-selection (back to the shell's single one).
pub(crate) fn clear_multi() {
    *MULTI.write() = Vec::new();
}

/// The multi-selection published by the canvas/layers packages (empty when the
/// shell's single selection is in use).
pub(crate) fn published() -> Vec<usize> {
    MULTI()
}

/// The indices the Inspector should show: the published multi-selection when
/// there is one, else the shell's single selection.
pub(crate) fn effective(selected: Option<usize>) -> Vec<usize> {
    published_or_single(selected, &MULTI())
}

/// The pure selection rule behind [`effective`] (tested without a runtime).
pub(crate) fn published_or_single(selected: Option<usize>, published: &[usize]) -> Vec<usize> {
    if published.is_empty() {
        selected.into_iter().collect()
    } else {
        published.to_vec()
    }
}

/// How many elements the canvas has selected when that is more than one and the
/// shell's primary is among them; `None` otherwise (then nothing is said).
pub(crate) fn selected_beyond_primary(selected: Option<usize>, canvas: &[usize]) -> Option<usize> {
    let primary = selected?;
    (canvas.len() > 1 && canvas.contains(&primary)).then_some(canvas.len())
}

/// Keep only indices that still address an element, de-duplicated and sorted.
pub(crate) fn valid(ed: &Editor, indices: &[usize]) -> Vec<usize> {
    let len = ed.document().elements.len();
    let mut out: Vec<usize> = indices
        .iter()
        .copied()
        .filter(|i| *i < len)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    out.dedup();
    out
}

/// Whether every element at `indices` has the same kind.
#[allow(dead_code)]
pub(crate) fn same_kind(ed: &Editor, indices: &[usize]) -> bool {
    let mut kinds = indices
        .iter()
        .filter_map(|i| ed.document().elements.get(*i).map(kind_key));
    let Some(first) = kinds.next() else {
        return false;
    };
    kinds.all(|k| k == first)
}

/// A stable key for an element kind (used to decide which fields apply).
pub(crate) fn kind_key(el: &LabelElement) -> &'static str {
    match el {
        LabelElement::Text(_) => "text",
        LabelElement::Barcode(_) => "barcode",
        LabelElement::Qr(_) => "qr",
        LabelElement::Matrix2d(_) => "matrix2d",
        LabelElement::Image(_) => "image",
        LabelElement::Line(_) => "line",
        LabelElement::Rect(_) => "rect",
        LabelElement::Ellipse(_) => "ellipse",
        LabelElement::Date(_) => "date",
        LabelElement::Counter(_) => "counter",
        LabelElement::Table(_) => "table",
        LabelElement::Group(_) => "group",
        LabelElement::RawPassthrough(_) => "printer-code",
        _ => "element",
    }
}

/// The lock/hidden state of a selection (D-06: locked layers are read-only).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct LockState {
    /// At least one selected element is locked.
    pub(crate) any_locked: bool,
    /// Every selected element is locked.
    pub(crate) all_locked: bool,
    /// How many selected elements are locked (0 when none).
    pub(crate) locked_count: usize,
    /// At least one selected element is hidden (it will not print).
    pub(crate) any_hidden: bool,
}

/// The lock/hidden state of the elements at `indices`.
pub(crate) fn lock_state(ed: &Editor, indices: &[usize]) -> LockState {
    let mut state = LockState::default();
    let mut total = 0;
    for i in indices {
        let Some(el) = ed.document().elements.get(*i) else {
            continue;
        };
        total += 1;
        let common = el.common();
        state.any_locked |= common.locked;
        state.any_hidden |= common.hidden;
        state.locked_count += usize::from(common.locked);
    }
    state.all_locked = total > 0 && state.locked_count == total;
    state
}

/// The common value of a list, or `None` when the values differ (Mixed).
pub(crate) fn common_value(values: &[f64]) -> Option<f64> {
    let mut it = values.iter().copied();
    let first = it.next()?;
    it.all(|v| (v - first).abs() < 1e-9).then_some(first)
}

/// The frames of the elements at `indices`.
pub(crate) fn frames(ed: &Editor, indices: &[usize]) -> Vec<Rect> {
    indices
        .iter()
        .filter_map(|i| ed.document().elements.get(*i).map(|e| e.common().frame))
        .collect()
}

/// A frame field the Position and size group edits.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum FrameField {
    /// Horizontal position in micrometres.
    X,
    /// Vertical position in micrometres.
    Y,
    /// Width in micrometres.
    W,
    /// Height in micrometres.
    H,
}

impl FrameField {
    /// The current value of this field in `frame`.
    pub(crate) fn get(self, frame: Rect) -> f64 {
        match self {
            Self::X => f64::from(frame.x.0) / 1000.0,
            Self::Y => f64::from(frame.y.0) / 1000.0,
            Self::W => f64::from(frame.w.0) / 1000.0,
            Self::H => f64::from(frame.h.0) / 1000.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reyin_model::units::Um;

    #[test]
    fn the_panel_names_the_selection_size_only_when_several_are_selected() {
        assert_eq!(selected_beyond_primary(Some(1), &[0, 1, 2]), Some(3));
        // One element, none, or a primary the canvas set does not hold: nothing to say.
        assert_eq!(selected_beyond_primary(Some(1), &[1]), None);
        assert_eq!(selected_beyond_primary(Some(1), &[]), None);
        assert_eq!(selected_beyond_primary(None, &[0, 1]), None);
        assert_eq!(selected_beyond_primary(Some(5), &[0, 1]), None);
    }

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect {
            x: Um(x),
            y: Um(y),
            w: Um(w),
            h: Um(h),
        }
    }

    #[test]
    fn mixed_values_are_only_equal_when_every_value_matches() {
        assert_eq!(common_value(&[7.1, 7.1]), Some(7.1));
        assert_eq!(common_value(&[7.1, 8.0]), None);
        assert_eq!(common_value(&[]), None);
    }

    #[test]
    fn frame_fields_read_the_frame_in_millimetres() {
        let f = rect(7_100, 10_200, 47_200, 16_000);
        assert_eq!(FrameField::X.get(f), 7.1);
        assert_eq!(FrameField::Y.get(f), 10.2);
        assert_eq!(FrameField::W.get(f), 47.2);
        assert_eq!(FrameField::H.get(f), 16.0);
    }

    #[test]
    fn lock_state_covers_one_and_many() {
        let mut ed = Editor::new(crate::test_label_document(40_000, 40_000));
        assert_eq!(lock_state(&ed, &[0]), LockState::default());
        ed.apply(reyin_editor_core::Command::PatchElement {
            index: 0,
            patch: reyin_editor_core::ElementPatch::Locked { locked: true },
        })
        .expect("lock");
        let one = lock_state(&ed, &[0]);
        assert!(one.any_locked && one.all_locked && one.locked_count == 1);
        let many = lock_state(&ed, &[0, 1]);
        assert!(many.any_locked && !many.all_locked && many.locked_count == 1);
        ed.apply(reyin_editor_core::Command::PatchElement {
            index: 1,
            patch: reyin_editor_core::ElementPatch::Hidden { hidden: true },
        })
        .expect("hide");
        assert!(lock_state(&ed, &[0, 1]).any_hidden);
    }

    #[test]
    fn a_published_multi_selection_wins_over_the_single_one() {
        assert_eq!(published_or_single(Some(3), &[]), vec![3]);
        assert_eq!(published_or_single(None, &[]), Vec::<usize>::new());
        assert_eq!(published_or_single(Some(3), &[1, 2]), vec![1, 2]);
    }
}
