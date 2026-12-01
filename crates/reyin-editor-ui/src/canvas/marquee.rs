//! Marquee (rubber-band) selection geometry.

use reyin_model::label::Element as LabelElement;

use super::geometry::{FramePx, footprint_px};

/// A drag rectangle in preview pixels; the corners may be in any order.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Marquee {
    /// Where the drag started, X.
    pub(crate) x0: f64,
    /// Where the drag started, Y.
    pub(crate) y0: f64,
    /// The pointer now, X.
    pub(crate) x1: f64,
    /// The pointer now, Y.
    pub(crate) y1: f64,
}

impl Marquee {
    /// A mark from `(x0, y0)` to `(x1, y1)`.
    pub(crate) fn new(x0: f64, y0: f64, x1: f64, y1: f64) -> Self {
        Self { x0, y0, x1, y1 }
    }

    /// The rectangle in canvas order (positive width and height).
    pub(crate) fn normalized(self) -> FramePx {
        FramePx {
            x: self.x0.min(self.x1),
            y: self.y0.min(self.y1),
            w: (self.x1 - self.x0).abs(),
            h: (self.y1 - self.y0).abs(),
        }
    }

    /// Whether the pointer moved far enough to count as a marquee (a click
    /// clears the selection instead of selecting everything under a point).
    pub(crate) fn is_drag(self) -> bool {
        let r = self.normalized();
        r.w >= 3.0 || r.h >= 3.0
    }

    /// The visible elements that overlap the marquee, in stacking order.
    pub(crate) fn selected(self, elements: &[LabelElement]) -> Vec<usize> {
        let mark = self.normalized();
        elements
            .iter()
            .enumerate()
            .filter(|(_, el)| !el.common().hidden)
            .filter(|(_, el)| footprint_px(el).intersects(mark))
            .map(|(i, _)| i)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reyin_model::label::LabelDocument;

    fn elements() -> Vec<LabelElement> {
        let d: LabelDocument = LabelDocument::from_json_slice(
            br#"{"schemaVersion":1,"id":"01J8PK2R0V0A1B2C3D4E5FGH6J","name":"t",
                "media":{"size":{"width":40000,"length":40000},"kind":"die-cut","dpi":"use-printer"},
                "meta":{"created":"2026-01-01T00:00:00Z","modified":"2026-01-01T00:00:00Z"},
                "elements":[
                  {"type":"rect","id":"a","frame":{"x":0,"y":0,"w":10000,"h":10000},"strokeUm":100},
                  {"type":"rect","id":"b","frame":{"x":20000,"y":0,"w":10000,"h":10000},"strokeUm":100},
                  {"type":"rect","id":"c","frame":{"x":0,"y":0,"w":10000,"h":10000},"strokeUm":100,"hidden":true}
                ]}"#,
        )
        .expect("parses");
        d.elements
    }

    #[test]
    fn normalizes_any_drag_direction() {
        let m = Marquee::new(50.0, 80.0, 10.0, 20.0).normalized();
        assert_eq!((m.x, m.y, m.w, m.h), (10.0, 20.0, 40.0, 60.0));
        assert!(!Marquee::new(10.0, 10.0, 11.0, 11.0).is_drag());
        assert!(Marquee::new(10.0, 10.0, 30.0, 11.0).is_drag());
    }

    #[test]
    fn a_rotated_element_is_selected_by_its_physical_footprint() {
        let element: LabelElement = serde_json::from_value(serde_json::json!({
            "type": "rect", "id": "r", "rotation": 90,
            "frame": {"x": 10000, "y": 20000, "w": 20000, "h": 5000}, "strokeUm": 100
        }))
        .expect("rotated rect");
        let um = super::super::geometry::um_to_px;
        // The swapped footprint is x 17.5..22.5 mm, y 12.5..32.5 mm.
        let mark = Marquee::new(
            um(reyin_model::units::Um(18000)),
            um(reyin_model::units::Um(13000)),
            um(reyin_model::units::Um(22000)),
            um(reyin_model::units::Um(32000)),
        );
        assert_eq!(mark.selected(std::slice::from_ref(&element)), vec![0]);
        // A mark over the old unrotated box misses the physical footprint.
        let old = Marquee::new(
            um(reyin_model::units::Um(11000)),
            um(reyin_model::units::Um(20500)),
            um(reyin_model::units::Um(12000)),
            um(reyin_model::units::Um(21000)),
        );
        assert!(old.selected(&[element]).is_empty());
    }

    #[test]
    fn selects_visible_overlapping_elements_only() {
        let els = elements();
        let mm = super::super::geometry::mm_to_px;
        let mark = Marquee::new(-1.0, -1.0, mm(15.0), mm(15.0));
        assert_eq!(mark.selected(&els), vec![0], "hidden c and far b are out");
        let all = Marquee::new(-1.0, -1.0, mm(40.0), mm(15.0));
        assert_eq!(all.selected(&els), vec![0, 1]);
        let reversed = Marquee::new(mm(40.0), mm(15.0), -1.0, -1.0);
        assert_eq!(
            reversed.selected(&els),
            vec![0, 1],
            "drag direction is irrelevant"
        );
    }
}
