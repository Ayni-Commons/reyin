//! Canvas multi-selection and the canvas clipboard.
//!
//! Selection is kept outside the `Editor` signal: changing it must not dirty the
//! preview memo (a full re-render per click would break live dragging). The
//! shell's single-selection `Signal<Option<usize>>` keeps the primary (active)
//! index so the Inspector and Layers panel keep working; this module is the one
//! source of truth for the set. The Inspector reads it for the multi-select Inspector.

use std::collections::BTreeSet;

use dioxus::prelude::*;
use reyin_model::label::Element as LabelElement;

use super::geometry::{FramePx, footprint_px, union_frames};

/// The selected elements, with the primary (active) one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Selection {
    indices: BTreeSet<usize>,
    primary: Option<usize>,
}

impl Selection {
    /// Exactly one element selected.
    pub(crate) fn single(index: usize) -> Self {
        Self {
            indices: BTreeSet::from([index]),
            primary: Some(index),
        }
    }

    /// Replace the selection with one element.
    pub(crate) fn set_single(&mut self, index: usize) {
        self.indices = BTreeSet::from([index]);
        self.primary = Some(index);
    }

    /// Add an element (already selected elements stay selected).
    pub(crate) fn add(&mut self, index: usize) {
        self.indices.insert(index);
        self.primary = Some(index);
    }

    /// Shift-click semantics: add if missing, remove if present. Removing the
    /// primary promotes the first remaining element.
    pub(crate) fn toggle(&mut self, index: usize) {
        if self.indices.remove(&index) {
            if self.primary == Some(index) {
                self.primary = self.indices.iter().next().copied();
            }
        } else {
            self.indices.insert(index);
            self.primary = Some(index);
        }
    }

    /// Select every index in `0..len`, keeping a valid primary.
    pub(crate) fn select_all(&mut self, len: usize) {
        self.indices = (0..len).collect();
        if self.primary.is_none_or(|i| i >= len) {
            self.primary = self.indices.iter().next().copied();
        }
    }

    /// Forget everything.
    pub(crate) fn clear(&mut self) {
        self.indices.clear();
        self.primary = None;
    }

    /// Drop indices that no longer address an element after a delete or undo.
    pub(crate) fn retain_valid(&mut self, len: usize) {
        self.indices.retain(|i| *i < len);
        if self.primary.is_none_or(|i| i >= len) {
            self.primary = self.indices.iter().next().copied();
        }
    }

    /// Keep the same layers selected after moving one layer in the stack.
    pub(crate) fn remap_reorder(&mut self, from: usize, to: usize) {
        let remap = |index| match index {
            index if index == from => to,
            index if from < index && index <= to => index - 1,
            index if to <= index && index < from => index + 1,
            index => index,
        };
        self.indices = self.indices.iter().copied().map(remap).collect();
        self.primary = self.primary.map(remap);
    }

    /// Whether there is nothing selected.
    pub(crate) fn is_empty(&self) -> bool {
        self.indices.is_empty()
    }

    /// How many elements are selected.
    pub(crate) fn len(&self) -> usize {
        self.indices.len()
    }

    /// Whether exactly one element is selected.
    pub(crate) fn is_single(&self) -> bool {
        self.indices.len() == 1
    }

    /// Whether `index` is selected.
    pub(crate) fn contains(&self, index: usize) -> bool {
        self.indices.contains(&index)
    }

    /// The primary (active) element.
    pub(crate) fn primary(&self) -> Option<usize> {
        self.primary
    }

    /// Make `index` the primary without changing the set.
    pub(crate) fn set_primary(&mut self, index: usize) {
        if self.indices.contains(&index) {
            self.primary = Some(index);
        }
    }

    /// The selected indices in ascending order (stable for tests and commands).
    pub(crate) fn indices(&self) -> Vec<usize> {
        self.indices.iter().copied().collect()
    }

    /// Move the primary to the previous/next *selected* element, preserving the
    /// rest of a multi-selection. With nothing selected it selects the first (or
    /// last, for direction -1) element. Used by the bracket keys.
    pub(crate) fn cycle_primary(&mut self, len: usize, direction: i32) {
        if len == 0 {
            self.clear();
            return;
        }
        let selected: Vec<usize> = self.indices.iter().copied().filter(|i| *i < len).collect();
        if selected.is_empty() {
            self.set_single(if direction > 0 { 0 } else { len - 1 });
            return;
        }
        let current = self
            .primary
            .and_then(|primary| selected.iter().position(|index| *index == primary))
            .unwrap_or(0);
        let next = (current as i32 + direction).rem_euclid(selected.len() as i32) as usize;
        self.primary = Some(selected[next]);
    }

    /// Add the primary element to a multi-selection, or remove it (the keyboard
    /// equivalent of Shift+click).
    pub(crate) fn toggle_primary(&mut self) {
        if let Some(primary) = self.primary {
            self.toggle(primary);
        }
    }

    /// The pixel bounds of the selected elements, or None when nothing visible
    /// is selected (hidden elements are not on the canvas).
    pub(crate) fn bounds(&self, elements: &[LabelElement]) -> Option<FramePx> {
        union_frames(self.indices.iter().filter_map(|i| {
            elements
                .get(*i)
                .filter(|el| !el.common().hidden)
                .map(footprint_px)
        }))
    }
}

/// The selection shared by the canvas, context menu, tool row and keyboard.
pub(crate) static SELECTION: GlobalSignal<Selection> = Signal::global(Selection::default);

/// Elements copied or cut from the canvas, newest offset step and all.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct CanvasClipboard {
    /// The copied elements, in their original stacking order.
    pub(crate) elements: Vec<LabelElement>,
    /// How many paste operations happened since the copy.
    pub(crate) pastes: u32,
    pub(crate) images: std::sync::Arc<std::collections::BTreeMap<String, String>>,
}

impl CanvasClipboard {
    /// Whether there is anything to paste.
    pub(crate) fn is_empty(&self) -> bool {
        self.elements.is_empty()
    }

    /// Replace the clipboard with a fresh copy (resets the paste offset).
    pub(crate) fn set(&mut self, elements: Vec<LabelElement>) {
        self.elements = elements;
        self.pastes = 0;
        self.images = Default::default();
    }
}

/// The canvas clipboard. It is separate from the single-element menu clipboard
/// (`actions::CLIPBOARD`) because a multi-selection copies several elements.
pub(crate) static CLIPBOARD: GlobalSignal<CanvasClipboard> =
    Signal::global(CanvasClipboard::default);

/// Publish a selection to the shell's primary signal and the shared canvas
/// selection in one step, so every mounted surface agrees.
pub(crate) fn publish(mut selected: Signal<Option<usize>>, next: Selection) {
    let primary = next.primary();
    *SELECTION.write() = next;
    selected.set(primary);
}

#[cfg(test)]
mod tests {
    use super::*;
    use reyin_model::label::LabelDocument;
    use reyin_model::units::Um;

    fn elements() -> Vec<LabelElement> {
        let d: LabelDocument = LabelDocument::from_json_slice(
            br#"{"schemaVersion":1,"id":"01J8PK2R0V0A1B2C3D4E5FGH6J","name":"t",
                "media":{"size":{"width":40000,"length":40000},"kind":"die-cut","dpi":"use-printer"},
                "meta":{"created":"2026-01-01T00:00:00Z","modified":"2026-01-01T00:00:00Z"},
                "elements":[
                  {"type":"rect","id":"a","frame":{"x":0,"y":0,"w":10000,"h":10000},"strokeUm":100},
                  {"type":"rect","id":"b","frame":{"x":10000,"y":10000,"w":20000,"h":10000},"strokeUm":100},
                  {"type":"rect","id":"c","frame":{"x":30000,"y":30000,"w":10000,"h":10000},"strokeUm":100,"hidden":true}
                ]}"#,
        )
        .expect("parses");
        d.elements
    }

    #[test]
    fn toggle_adds_removes_and_promotes_a_primary() {
        let mut s = Selection::default();
        assert!(s.is_empty());
        s.set_single(2);
        assert_eq!(s.primary(), Some(2));
        s.toggle(0);
        assert_eq!(s.indices(), vec![0, 2]);
        assert_eq!(s.primary(), Some(0));
        s.toggle(0);
        assert_eq!(s.indices(), vec![2]);
        assert_eq!(s.primary(), Some(2), "the removed primary falls back");
        s.toggle(2);
        assert!(s.is_empty());
        assert_eq!(s.primary(), None);
    }

    #[test]
    fn select_all_and_retain_valid_keep_the_primary_sane() {
        let mut s = Selection::default();
        s.select_all(3);
        assert_eq!(s.len(), 3);
        assert_eq!(s.primary(), Some(0));
        s.set_primary(2);
        s.retain_valid(2);
        assert_eq!(s.indices(), vec![0, 1]);
        assert_eq!(s.primary(), Some(0), "the primary was removed");
        s.retain_valid(0);
        assert!(s.is_empty());
        s.select_all(0);
        assert_eq!(s.primary(), None);
    }

    #[test]
    fn keyboard_cycle_and_toggle_primary() {
        let mut s = Selection::default();
        s.cycle_primary(3, 1);
        assert_eq!(s.indices(), vec![0], "nothing selected starts at the first");
        s.set_single(0);
        s.add(2);
        s.set_primary(2);
        s.cycle_primary(4, 1);
        assert_eq!(
            s.indices(),
            vec![0, 2],
            "cycling preserves the multi-selection"
        );
        assert_eq!(
            s.primary(),
            Some(0),
            "the primary wraps through selected members"
        );
        s.cycle_primary(4, -1);
        assert_eq!(s.indices(), vec![0, 2]);
        assert_eq!(s.primary(), Some(2));
        s.toggle_primary();
        assert_eq!(
            s.indices(),
            vec![0],
            "Alt+Space removing the primary keeps the rest"
        );
        let mut empty = Selection::default();
        empty.cycle_primary(0, 1);
        assert!(empty.is_empty());
    }
    #[test]
    fn bounds_union_selected_visible_elements() {
        let els = elements();
        let mut s = Selection::default();
        s.set_single(0);
        s.toggle(1);
        let b = s.bounds(&els).expect("bounds");
        assert_eq!(b.x, 0.0);
        assert!(b.w > 0.0 && b.h > 0.0);
        // Index 2 is hidden: it is not on the canvas and does not extend bounds.
        s.toggle(2);
        let with_hidden = s.bounds(&els).expect("bounds");
        assert_eq!(with_hidden, b);
        s.clear();
        assert!(s.bounds(&els).is_none());
        // An out-of-range index alone is ignored rather than panicking.
        s.add(99);
        assert!(s.bounds(&els).is_none());
    }

    #[test]
    fn clipboard_round_trips_and_resets_the_paste_step() {
        let els = elements();
        let mut clip = CanvasClipboard::default();
        assert!(clip.is_empty());
        clip.set(els[..2].to_vec());
        assert_eq!(clip.elements.len(), 2);
        clip.pastes = 4;
        clip.set(vec![els[0].clone()]);
        assert_eq!(clip.pastes, 0, "a new copy resets the offset");
        assert!(!clip.is_empty());
    }

    #[test]
    fn bounds_use_the_rotated_physical_footprint() {
        let element: LabelElement = serde_json::from_value(serde_json::json!({
            "type": "rect", "id": "r", "rotation": 90,
            "frame": {"x": 10000, "y": 20000, "w": 20000, "h": 5000}, "strokeUm": 100
        }))
        .expect("rotated rect");
        let bounds = Selection::single(0).bounds(&[element]).expect("bounds");
        let w = super::super::geometry::um_to_px(Um(5000));
        let h = super::super::geometry::um_to_px(Um(20000));
        assert!((bounds.w - w).abs() < 1e-9, "{bounds:?}");
        assert!((bounds.h - h).abs() < 1e-9, "{bounds:?}");
    }

    #[test]
    fn frame_bounds_use_micrometres_as_pixels() {
        let els = elements();
        let s = Selection::single(0);
        let b = s.bounds(&els).expect("bounds");
        assert!((b.w - super::super::geometry::um_to_px(Um(10000))).abs() < 1e-9);
    }
}
