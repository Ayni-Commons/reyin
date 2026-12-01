//! Copy, cut, paste, delete and nudge: the edits behind the keyboard shortcuts
//! and the right-click menu. The clipboard itself is held by the UI as an
//! `Option<Element>`; these helpers only read and write the document.

use super::{Command, EditError, Editor, Element, ElementPatch, collect_ids, common_mut, reid};
use reyin_model::units::Um;

/// The element as it must be replaced when its frame changes size, if a plain
/// frame patch is not enough: a line keeps its shape inside the new box, so its
/// end point scales with the width and height (`None` for every other kind, and for a
/// line whose size did not change, i.e. a move).
pub fn frame_update(el: &Element, frame: reyin_model::geometry::Rect) -> Option<Element> {
    let Element::Line(line) = el else {
        return None;
    };
    let old = line.common.frame;
    if (old.w, old.h) == (frame.w, frame.h) {
        return None;
    }
    let scale = |v: Um, new: Um, old: Um| -> Um {
        if old.0 <= 0 {
            return v;
        }
        let scaled = i128::from(v.0) * i128::from(new.0) / i128::from(old.0);
        Um(scaled.clamp(-2_000_000_000, 2_000_000_000) as i32)
    };
    let mut line = line.clone();
    line.x2 = scale(line.x2, frame.w, old.w);
    line.y2 = scale(line.y2, frame.h, old.h);
    line.common.frame = frame;
    Some(Element::Line(line))
}

/// How far a pasted element sits from where it was copied, in micrometres (2 mm).
pub const PASTE_OFFSET_UM: i32 = 2_000;

impl Editor {
    /// A copy of the element at `index` for the clipboard.
    pub fn copy_element(&self, index: usize) -> Result<Element, EditError> {
        let len = self.document().elements.len();
        self.document()
            .elements
            .get(index)
            .cloned()
            .ok_or(EditError::IndexOutOfBounds { index, len })
    }

    /// Remove the element at `index` and return it for the clipboard (one undo step).
    pub fn cut_element(&mut self, index: usize) -> Result<Element, EditError> {
        let copy = self.copy_element(index)?;
        self.apply(Command::RemoveElement { index })?;
        Ok(copy)
    }

    /// Paste `element` on top of the stack with a new unique id, shifted by
    /// `times` x 2 mm right and down (so repeated pastes do not pile up),
    /// and unlocked; returns its index. One undo step.
    pub fn paste_element(&mut self, element: &Element, times: u32) -> Result<usize, EditError> {
        let mut copy = element.clone();
        let mut used = std::collections::HashSet::new();
        collect_ids(&self.document().elements, &mut used);
        reid(&mut copy, &mut used);
        let shift = PASTE_OFFSET_UM.saturating_mul(i32::try_from(times).unwrap_or(i32::MAX));
        let common = common_mut(&mut copy);
        common.frame.x = Um(common.frame.x.0.saturating_add(shift));
        common.frame.y = Um(common.frame.y.0.saturating_add(shift));
        common.locked = false;
        let index = self.document().elements.len();
        self.apply(Command::AddElement {
            element: copy,
            index,
        })?;
        Ok(index)
    }

    /// Take back the last `steps` edits as if they never happened: they are undone
    /// and also dropped from the redo list (used when an edit is refused after the fact).
    pub fn rollback(&mut self, steps: usize) {
        for _ in 0..steps {
            self.undo();
        }
        self.redo.clear();
    }

    /// Give the element at `index` a new frame (one undo step). Moving only
    /// changes the position; resizing a line also scales its end point so the
    /// line follows its box ([`frame_update`]).
    pub fn set_frame(
        &mut self,
        index: usize,
        frame: reyin_model::geometry::Rect,
    ) -> Result<(), EditError> {
        let el = self.copy_element(index)?;
        match frame_update(&el, frame) {
            Some(element) => self.apply(Command::UpdateElement { index, element }),
            None => self.apply(Command::PatchElement {
                index,
                patch: ElementPatch::Frame { frame },
            }),
        }
    }

    /// Delete the element at `index` (one undo step).
    pub fn delete_element(&mut self, index: usize) -> Result<(), EditError> {
        self.apply(Command::RemoveElement { index })
    }

    /// Move the element at `index` by `dx` and `dy` micrometres. A locked
    /// element does not move (returns `Ok(false)`); the frame stays on the label's
    /// positive side (x and y never go below 0).
    pub fn nudge_element(&mut self, index: usize, dx: i32, dy: i32) -> Result<bool, EditError> {
        let el = self.copy_element(index)?;
        let c = el.common();
        if c.locked {
            return Ok(false);
        }
        let mut frame = c.frame;
        frame.x = Um(frame.x.0.saturating_add(dx).max(0));
        frame.y = Um(frame.y.0.saturating_add(dy).max(0));
        if frame == c.frame {
            return Ok(false);
        }
        self.apply(Command::PatchElement {
            index,
            patch: ElementPatch::Frame { frame },
        })?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reyin_model::label::LabelDocument;

    fn editor() -> Editor {
        let mut d = LabelDocument::from_json_slice(
            br#"{"schemaVersion":1,"id":"01J8PK2R0V0A1B2C3D4E5FGH6J","name":"t",
                "media":{"size":{"width":40000,"length":40000},"kind":"die-cut","dpi":"use-printer"},
                "meta":{"created":"2026-01-01T00:00:00Z","modified":"2026-01-01T00:00:00Z"}}"#,
        )
        .expect("parses");
        d.elements = ["a", "b"]
            .iter()
            .map(|id| {
                serde_json::from_value(serde_json::json!({
                    "type": "text", "id": id, "text": id, "locked": *id == "b",
                    "frame": {"x": 1000, "y": 1000, "w": 10000, "h": 5000}
                }))
                .expect("text")
            })
            .collect();
        Editor::new(d)
    }

    fn ids(ed: &Editor) -> Vec<String> {
        ed.document()
            .elements
            .iter()
            .map(|e| e.common().id.clone())
            .collect()
    }

    #[test]
    fn copy_then_paste_adds_a_unique_offset_unlocked_copy_on_top() {
        let mut ed = editor();
        let clip = ed.copy_element(1).expect("copy");
        let i = ed.paste_element(&clip, 1).expect("paste");
        assert_eq!(i, 2);
        let pasted = &ed.document().elements[2].common().clone();
        assert_eq!(pasted.id, "b-2");
        assert!(!pasted.locked, "a pasted copy can be moved");
        assert_eq!(pasted.frame.x.0, 3000);
        assert_eq!(pasted.frame.y.0, 3000);
        // Pasting again gives another unique id.
        ed.paste_element(&clip, 2).expect("paste again");
        assert_eq!(ids(&ed), ["a", "b", "b-2", "b-3"]);
        assert_eq!(ed.document().elements[3].common().frame.x.0, 5000);
    }

    #[test]
    fn paste_survives_deleting_the_original_and_undoes_in_one_step() {
        let mut ed = editor();
        let clip = ed.copy_element(0).expect("copy");
        ed.delete_element(0).expect("delete");
        ed.paste_element(&clip, 1).expect("paste");
        assert_eq!(ids(&ed), ["b", "a"], "the id is free again");
        ed.undo();
        assert_eq!(ids(&ed), ["b"]);
        ed.redo();
        assert_eq!(ids(&ed), ["b", "a"]);
    }

    #[test]
    fn cut_removes_returns_and_undoes() {
        let mut ed = editor();
        let clip = ed.cut_element(0).expect("cut");
        assert_eq!(clip.common().id, "a");
        assert_eq!(ids(&ed), ["b"]);
        ed.undo();
        assert_eq!(ids(&ed), ["a", "b"]);
        assert!(ed.cut_element(9).is_err());
        assert!(ed.copy_element(9).is_err());
    }

    fn with_line() -> Editor {
        let mut ed = editor();
        let line: Element = serde_json::from_value(serde_json::json!({
            "type": "line", "id": "l", "frame": {"x": 1000, "y": 1000, "w": 20000, "h": 10000},
            "x2": 20000, "y2": 10000, "thicknessUm": 300
        }))
        .expect("line");
        ed.apply(Command::AddElement {
            element: line,
            index: 2,
        })
        .expect("add");
        ed
    }

    #[test]
    fn resizing_a_line_scales_its_end_point_and_undoes_exactly() {
        let mut ed = with_line();
        let mut f = ed.document().elements[2].common().frame;
        f.w = Um(40_000);
        f.h = Um(5_000);
        ed.set_frame(2, f).expect("resize");
        let Element::Line(l) = &ed.document().elements[2] else {
            panic!("line")
        };
        assert_eq!((l.x2.0, l.y2.0), (40_000, 5_000));
        assert_eq!(l.common.frame, f);
        ed.undo();
        let Element::Line(l) = &ed.document().elements[2] else {
            panic!("line")
        };
        assert_eq!((l.x2.0, l.y2.0), (20_000, 10_000));
        assert_eq!(l.common.frame.w.0, 20_000);
    }

    #[test]
    fn moving_a_line_or_resizing_other_shapes_is_a_plain_frame_change() {
        let mut ed = with_line();
        let mut f = ed.document().elements[2].common().frame;
        f.x = Um(5_000);
        ed.set_frame(2, f).expect("move");
        let Element::Line(l) = &ed.document().elements[2] else {
            panic!("line")
        };
        assert_eq!((l.x2.0, l.y2.0), (20_000, 10_000), "a move keeps the shape");
        let mut g = ed.document().elements[0].common().frame;
        g.w = Um(30_000);
        assert!(frame_update(&ed.document().elements[0], g).is_none());
        ed.set_frame(0, g).expect("resize text");
        assert_eq!(ed.document().elements[0].common().frame.w.0, 30_000);
        // A reversed line (going left and up) keeps its direction.
        let mut ed = with_line();
        let Element::Line(mut l) = ed.document().elements[2].clone() else {
            panic!("line")
        };
        l.x2 = Um(-20_000);
        ed.apply(Command::UpdateElement {
            index: 2,
            element: Element::Line(l),
        })
        .expect("update");
        let mut f = ed.document().elements[2].common().frame;
        f.w = Um(10_000);
        ed.set_frame(2, f).expect("resize");
        let Element::Line(l) = &ed.document().elements[2] else {
            panic!("line")
        };
        assert_eq!(l.x2.0, -10_000);
    }

    #[test]
    fn a_vertical_line_stays_vertical_when_its_box_is_widened() {
        let mut ed = with_line();
        let Element::Line(mut l) = ed.document().elements[2].clone() else {
            panic!("line")
        };
        l.x2 = Um(0);
        l.common.frame.w = Um(1000);
        ed.apply(Command::UpdateElement {
            index: 2,
            element: Element::Line(l),
        })
        .expect("update");
        let mut f = ed.document().elements[2].common().frame;
        f.w = Um(4000);
        f.h = Um(30_000);
        ed.set_frame(2, f).expect("resize");
        let Element::Line(l) = &ed.document().elements[2] else {
            panic!("line")
        };
        assert_eq!((l.x2.0, l.y2.0), (0, 30_000));
    }

    #[test]
    fn rollback_undoes_and_forgets() {
        let mut ed = editor();
        ed.nudge_element(0, 500, 0).expect("nudge");
        ed.nudge_element(0, 500, 0).expect("nudge");
        ed.rollback(2);
        assert_eq!(ed.document().elements[0].common().frame.x.0, 1000);
        assert!(ed.redo().is_none(), "a rolled-back edit cannot be redone");
    }

    #[test]
    fn nudge_moves_unlocked_elements_and_clamps_at_the_edge() {
        let mut ed = editor();
        assert!(ed.nudge_element(0, 500, -300).expect("nudge"));
        let f = ed.document().elements[0].common().frame;
        assert_eq!((f.x.0, f.y.0), (1500, 700));
        assert!(ed.nudge_element(0, -99_999, -99_999).expect("nudge"));
        let f = ed.document().elements[0].common().frame;
        assert_eq!((f.x.0, f.y.0), (0, 0));
        assert!(!ed.nudge_element(0, -1, -1).expect("already at the edge"));
        assert!(!ed.nudge_element(1, 500, 0).expect("locked"));
        assert!(ed.nudge_element(9, 1, 1).is_err());
        ed.undo();
        let f = ed.document().elements[0].common().frame;
        assert_eq!((f.x.0, f.y.0), (1500, 700));
    }
}
