//! Pure canvas geometry: unit conversions, frame moves/resizes and hit tests.
//!
//! Everything here works in preview pixels at [`PREVIEW_DPI`] (1 px = 1 dot).
//! The canvas scales the picture with CSS, so the UI divides pointer deltas by
//! the zoom before it calls these functions.

use reyin_model::geometry::{Rect, Rotation};
use reyin_model::label::Element as LabelElement;
use reyin_model::units::Um;

/// The preview resolution, matching the preview renderer.
pub const PREVIEW_DPI: u16 = 203;
const UM_PER_INCH: f64 = 25_400.0;
/// Micrometres in one millimetre.
pub(crate) const UM_PER_MM: i32 = 1_000;

/// Convert micrometres to CSS pixels at the preview DPI (1 px = 1 dot).
pub fn um_to_px(um: Um) -> f64 {
    um.0 as f64 * PREVIEW_DPI as f64 / UM_PER_INCH
}
/// Convert CSS pixels to micrometres, rounded to the nearest whole micrometre.
pub fn px_to_um(px: f64) -> Um {
    Um((px * UM_PER_INCH / PREVIEW_DPI as f64).round() as i32)
}
/// Convert millimetres to preview pixels.
pub(crate) fn mm_to_px(mm: f64) -> f64 {
    um_to_px(Um((mm * f64::from(UM_PER_MM)).round() as i32))
}
/// Convert preview pixels to millimetres.
pub(crate) fn px_to_mm(px: f64) -> f64 {
    px_to_um(px).0 as f64 / f64::from(UM_PER_MM)
}

/// A frame in preview pixels, the coordinate space of the canvas overlays.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct FramePx {
    /// Left edge.
    pub x: f64,
    /// Top edge.
    pub y: f64,
    /// Width.
    pub w: f64,
    /// Height.
    pub h: f64,
}

impl FramePx {
    /// The pixel frame of a model rectangle.
    pub(crate) fn from_rect(frame: Rect) -> Self {
        Self {
            x: um_to_px(frame.x),
            y: um_to_px(frame.y),
            w: um_to_px(frame.w),
            h: um_to_px(frame.h),
        }
    }
    /// Left edge.
    pub(crate) fn left(self) -> f64 {
        self.x
    }
    /// Right edge.
    pub(crate) fn right(self) -> f64 {
        self.x + self.w
    }
    /// Top edge.
    pub(crate) fn top(self) -> f64 {
        self.y
    }
    /// Bottom edge.
    pub(crate) fn bottom(self) -> f64 {
        self.y + self.h
    }
    /// Horizontal centre.
    pub(crate) fn center_x(self) -> f64 {
        self.x + self.w / 2.0
    }
    /// Vertical centre.
    pub(crate) fn center_y(self) -> f64 {
        self.y + self.h / 2.0
    }
    /// The smallest frame containing both.
    pub(crate) fn union(self, other: Self) -> Self {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        Self {
            x,
            y,
            w: self.right().max(other.right()) - x,
            h: self.bottom().max(other.bottom()) - y,
        }
    }
    /// Whether two frames overlap (touching edges count).
    pub(crate) fn intersects(self, other: Self) -> bool {
        self.x <= other.right()
            && other.x <= self.right()
            && self.y <= other.bottom()
            && other.y <= self.bottom()
    }
    /// Convert the pixel frame back to a model rectangle.
    pub(crate) fn to_rect(self) -> Rect {
        Rect {
            x: px_to_um(self.x),
            y: px_to_um(self.y),
            w: px_to_um(self.w),
            h: px_to_um(self.h),
        }
    }
    /// Move by a pixel delta.
    pub(crate) fn shifted(self, dx: f64, dy: f64) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
            ..self
        }
    }
}

/// The smallest frame containing every frame in the iterator.
pub(crate) fn union_frames(frames: impl Iterator<Item = FramePx>) -> Option<FramePx> {
    frames.reduce(FramePx::union)
}

/// A resize handle on an element's frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    /// Top-left corner.
    Nw,
    /// Top edge.
    N,
    /// Top-right corner.
    Ne,
    /// Right edge.
    E,
    /// Bottom-right corner.
    Se,
    /// Bottom edge.
    S,
    /// Bottom-left corner.
    Sw,
    /// Left edge.
    W,
}

/// Every handle, clockwise from the top-left corner.
pub(crate) const HANDLES: [Handle; 8] = [
    Handle::Nw,
    Handle::N,
    Handle::Ne,
    Handle::E,
    Handle::Se,
    Handle::S,
    Handle::Sw,
    Handle::W,
];

/// The smallest frame edge in screen pixels; resize never crosses it.
pub(crate) const MIN_FRAME_PX: f64 = 4.0;
const MIN_PX: f64 = MIN_FRAME_PX;

fn affects_width(handle: Handle) -> bool {
    matches!(
        handle,
        Handle::Ne | Handle::E | Handle::Se | Handle::Nw | Handle::W | Handle::Sw
    )
}
fn affects_height(handle: Handle) -> bool {
    matches!(
        handle,
        Handle::Nw | Handle::N | Handle::Ne | Handle::Sw | Handle::S | Handle::Se
    )
}

/// Translate a frame by a pixel delta (drag-to-move).
pub fn move_frame(frame: Rect, dx: f64, dy: f64) -> Rect {
    Rect {
        x: px_to_um(um_to_px(frame.x) + dx),
        y: px_to_um(um_to_px(frame.y) + dy),
        w: frame.w,
        h: frame.h,
    }
}

/// Resize a frame by dragging a handle a pixel delta, clamping only the dragged
/// axis to the minimum size and never flipping.
pub fn resize_frame(frame: Rect, handle: Handle, dx: f64, dy: f64) -> Rect {
    let mut l = um_to_px(frame.x);
    let mut t = um_to_px(frame.y);
    let mut r = um_to_px(Um(frame.x.0 + frame.w.0));
    let mut b = um_to_px(Um(frame.y.0 + frame.h.0));
    match handle {
        Handle::Nw => {
            l += dx;
            t += dy;
        }
        Handle::N => {
            t += dy;
        }
        Handle::Ne => {
            r += dx;
            t += dy;
        }
        Handle::E => {
            r += dx;
        }
        Handle::Se => {
            r += dx;
            b += dy;
        }
        Handle::S => {
            b += dy;
        }
        Handle::Sw => {
            l += dx;
            b += dy;
        }
        Handle::W => {
            l += dx;
        }
    }
    if affects_width(handle) && r - l < MIN_PX {
        if matches!(handle, Handle::W | Handle::Nw | Handle::Sw) {
            l = r - MIN_PX;
        } else {
            r = l + MIN_PX;
        }
    }
    if affects_height(handle) && b - t < MIN_PX {
        if matches!(handle, Handle::N | Handle::Nw | Handle::Ne) {
            t = b - MIN_PX;
        } else {
            b = t + MIN_PX;
        }
    }
    Rect {
        x: px_to_um(l),
        y: px_to_um(t),
        w: px_to_um(r - l),
        h: px_to_um(b - t),
    }
}

/// The index of the topmost element whose frame contains the point, or None.
pub fn hit_test(elements: &[LabelElement], x_px: f64, y_px: f64) -> Option<usize> {
    elements.iter().enumerate().rev().find_map(|(i, el)| {
        footprint_px(el)
            .intersects(FramePx {
                x: x_px,
                y: y_px,
                w: 0.0,
                h: 0.0,
            })
            .then_some(i)
    })
}

/// The next quarter turn from `rotation`, moving `steps` steps clockwise
/// (negative goes counter-clockwise). The model stores quarter turns only.
pub(crate) fn rotate_step(rotation: Rotation, steps: i32) -> Rotation {
    let turns = i32::from(rotation.degrees() / 90);
    let next = (turns + steps).rem_euclid(4) as u16;
    Rotation::from_degrees(next * 90).unwrap_or(Rotation::R0)
}

/// The quarter turn a rotation-handle drag asks for: `(dx, dy)` is the pointer
/// delta in screen pixels from the drag start. Up is 0 degrees, right 90, down
/// 180 and left 270; the nearest quarter wins.
pub(crate) fn rotation_for_drag(dx: f64, dy: f64) -> Rotation {
    let angle = dx.atan2(-dy).to_degrees().rem_euclid(360.0);
    let quarter = ((angle + 45.0) / 90.0).floor() as u16 % 4;
    Rotation::from_degrees(quarter * 90).unwrap_or(Rotation::R0)
}

/// A quarter turn swaps width and height around the same centre. This is the
/// renderer's physical-bounds rule (see reyin-render layout::rotate_rect_um).
pub(crate) fn rotated_rect(frame: Rect, rotation: Rotation) -> Rect {
    match rotation {
        Rotation::R0 | Rotation::R180 => frame,
        Rotation::R90 | Rotation::R270 => {
            let cx = i64::from(frame.x.0) + i64::from(frame.w.0) / 2;
            let cy = i64::from(frame.y.0) + i64::from(frame.h.0) / 2;
            Rect {
                x: Um((cx - i64::from(frame.h.0) / 2) as i32),
                y: Um((cy - i64::from(frame.w.0) / 2) as i32),
                w: frame.h,
                h: frame.w,
            }
        }
    }
}

/// Whether the renderer honours this element kind's own rotation. Groups are
/// rotated through their parent space; date, counter, table and raw passthrough
/// content is drawn unrotated (a documented renderer limitation).
pub(crate) fn honors_rotation(element: &LabelElement) -> bool {
    !matches!(
        element,
        LabelElement::Group(_)
            | LabelElement::RawPassthrough(_)
            | LabelElement::Date(_)
            | LabelElement::Counter(_)
            | LabelElement::Table(_)
    )
}

/// The physical footprint of an element: its frame after the quarter turn when
/// the renderer honours it.
pub(crate) fn footprint(element: &LabelElement) -> Rect {
    if honors_rotation(element) {
        rotated_rect(element.common().frame, element.common().rotation)
    } else {
        element.common().frame
    }
}

/// The physical footprint in preview pixels.
pub(crate) fn footprint_px(element: &LabelElement) -> FramePx {
    FramePx::from_rect(footprint(element))
}

/// The physical footprint of a model frame when the element kind honours the
/// rotation (used for live previews).
pub(crate) fn footprint_of(frame: Rect, rotation: Rotation, honors: bool) -> Rect {
    if honors {
        rotated_rect(frame, rotation)
    } else {
        frame
    }
}

fn handle_direction(handle: Handle) -> (i32, i32) {
    match handle {
        Handle::Nw => (-1, -1),
        Handle::N => (0, -1),
        Handle::Ne => (1, -1),
        Handle::E => (1, 0),
        Handle::Se => (1, 1),
        Handle::S => (0, 1),
        Handle::Sw => (-1, 1),
        Handle::W => (-1, 0),
    }
}

fn handle_from_direction(x: i32, y: i32) -> Option<Handle> {
    Some(match (x.signum(), y.signum()) {
        (-1, -1) => Handle::Nw,
        (0, -1) => Handle::N,
        (1, -1) => Handle::Ne,
        (1, 0) => Handle::E,
        (1, 1) => Handle::Se,
        (0, 1) => Handle::S,
        (-1, 1) => Handle::Sw,
        (-1, 0) => Handle::W,
        _ => return None,
    })
}

/// The model-space resize handle for a physical handle on a rotated element.
pub(crate) fn model_handle(handle: Handle, rotation: Rotation) -> Handle {
    let (x, y) = handle_direction(handle);
    let (mx, my) = match rotation {
        Rotation::R0 => (x, y),
        Rotation::R90 => (y, -x),
        Rotation::R180 => (-x, -y),
        Rotation::R270 => (-y, x),
    };
    handle_from_direction(mx, my).unwrap_or(handle)
}

/// The model-space delta for a physical pointer delta on a rotated element.
pub(crate) fn model_delta(dx: f64, dy: f64, rotation: Rotation) -> (f64, f64) {
    match rotation {
        Rotation::R0 => (dx, dy),
        Rotation::R90 => (dy, -dx),
        Rotation::R180 => (-dx, -dy),
        Rotation::R270 => (-dy, dx),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reyin_model::label::LabelDocument;

    fn rect(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect {
            x: Um(x),
            y: Um(y),
            w: Um(w),
            h: Um(h),
        }
    }

    fn doc_with_rects() -> Vec<LabelElement> {
        let d: LabelDocument = LabelDocument::from_json_slice(
            br#"{"schemaVersion":1,"id":"01J8PK2R0V0A1B2C3D4E5FGH6J","name":"t",
                "media":{"size":{"width":40000,"length":40000},"kind":"die-cut","dpi":"use-printer"},
                "meta":{"created":"2026-01-01T00:00:00Z","modified":"2026-01-01T00:00:00Z"},
                "elements":[
                  {"type":"rect","id":"a","frame":{"x":0,"y":0,"w":10000,"h":10000},"strokeUm":100},
                  {"type":"rect","id":"b","frame":{"x":5000,"y":5000,"w":10000,"h":10000},"strokeUm":100}
                ]}"#,
        )
        .expect("parses");
        d.elements
    }

    #[test]
    fn um_px_roundtrip_is_within_one_micrometre() {
        for um in [0i32, 1000, 40000, 2_000_000] {
            let back = px_to_um(um_to_px(Um(um)));
            assert!((back.0 - um).abs() <= 1);
        }
    }

    #[test]
    fn millimetres_and_pixels_round_trip() {
        assert!((mm_to_px(1.0) - um_to_px(Um(1000))).abs() < 1e-9);
        assert!((px_to_mm(mm_to_px(25.4)) - 25.4).abs() < 0.01);
    }

    #[test]
    fn frame_px_union_and_intersection() {
        let a = FramePx {
            x: 0.0,
            y: 0.0,
            w: 10.0,
            h: 10.0,
        };
        let b = FramePx {
            x: 5.0,
            y: 5.0,
            w: 10.0,
            h: 10.0,
        };
        let u = a.union(b);
        assert_eq!((u.x, u.y, u.w, u.h), (0.0, 0.0, 15.0, 15.0));
        assert!(a.intersects(b));
        assert!(!a.intersects(FramePx {
            x: 11.0,
            y: 0.0,
            w: 1.0,
            h: 1.0
        }));
        let f = FramePx::from_rect(rect(1000, 2000, 10000, 5000));
        assert!((f.left() - um_to_px(Um(1000))).abs() < 1e-9);
        assert!((f.right() - um_to_px(Um(11000))).abs() < 1e-9);
        assert!((f.center_x() - um_to_px(Um(6000))).abs() < 1e-9);
    }

    #[test]
    fn move_frame_translates_and_preserves_size() {
        let f = rect(1000, 2000, 10000, 5000);
        let moved = move_frame(f, um_to_px(Um(5000)), um_to_px(Um(5000)));
        assert_eq!(moved.w, f.w);
        assert_eq!(moved.h, f.h);
        assert!((moved.x.0 - 5000 - 1000).abs() <= 2);
        assert!((moved.y.0 - 5000 - 2000).abs() <= 2);
    }

    #[test]
    fn resize_se_grows_and_keeps_origin() {
        let f = rect(1000, 1000, 10000, 10000);
        let grown = resize_frame(f, Handle::Se, um_to_px(Um(5000)), um_to_px(Um(3000)));
        assert!((grown.x.0 - 1000).abs() <= 1);
        assert!((grown.y.0 - 1000).abs() <= 1);
        assert!((grown.w.0 - 15000).abs() <= 2);
        assert!((grown.h.0 - 13000).abs() <= 2);
    }

    #[test]
    fn resize_nw_moves_and_shrinks() {
        let f = rect(1000, 1000, 10000, 10000);
        let shrunk = resize_frame(f, Handle::Nw, um_to_px(Um(4000)), um_to_px(Um(4000)));
        assert!((shrunk.w.0 - 6000).abs() <= 2);
        assert!((shrunk.h.0 - 6000).abs() <= 2);
        assert!((shrunk.x.0 - 5000).abs() <= 2);
        assert!((shrunk.y.0 - 5000).abs() <= 2);
    }

    #[test]
    fn resize_n_does_not_change_width() {
        let f = rect(1000, 1000, 10000, 10000);
        let r = resize_frame(f, Handle::N, 0.0, um_to_px(Um(3000)));
        assert!((r.w.0 - f.w.0).abs() <= 2);
        assert!(r.h.0 < f.h.0);
    }

    #[test]
    fn resize_e_does_not_change_height() {
        let f = rect(1000, 1000, 10000, 10000);
        let r = resize_frame(f, Handle::E, um_to_px(Um(3000)), 0.0);
        assert!(r.w.0 > f.w.0);
        assert!((r.h.0 - f.h.0).abs() <= 2);
    }

    #[test]
    fn resize_cannot_flip_below_minimum() {
        let f = rect(1000, 1000, 10000, 10000);
        let tiny = resize_frame(f, Handle::Se, -um_to_px(Um(20000)), -um_to_px(Um(20000)));
        assert!(tiny.w.0 > 0);
        assert!(tiny.h.0 > 0);
    }

    fn rotated_element(rotation: Rotation) -> LabelElement {
        serde_json::from_value(serde_json::json!({
            "type": "rect", "id": "r", "rotation": rotation.degrees(),
            "frame": {"x": 10000, "y": 20000, "w": 20000, "h": 5000}, "strokeUm": 100
        }))
        .expect("rotated rect")
    }

    #[test]
    fn a_quarter_turn_swaps_the_physical_footprint_around_the_centre() {
        let r0 = rotated_rect(rect(10_000, 20_000, 20_000, 5_000), Rotation::R0);
        assert_eq!(r0, rect(10_000, 20_000, 20_000, 5_000));
        let r90 = rotated_rect(rect(10_000, 20_000, 20_000, 5_000), Rotation::R90);
        assert_eq!(r90, rect(17_500, 12_500, 5_000, 20_000));
        let r180 = rotated_rect(rect(10_000, 20_000, 20_000, 5_000), Rotation::R180);
        assert_eq!(r180, rect(10_000, 20_000, 20_000, 5_000));
        let r270 = rotated_rect(rect(10_000, 20_000, 20_000, 5_000), Rotation::R270);
        assert_eq!(r270, r90);
    }

    #[test]
    fn the_footprint_honours_the_renderer_rules() {
        let rect_el = rotated_element(Rotation::R90);
        assert!(honors_rotation(&rect_el));
        assert_eq!(footprint(&rect_el), rect(17_500, 12_500, 5_000, 20_000));
        let date: LabelElement = serde_json::from_value(serde_json::json!({
            "type": "date", "id": "d", "rotation": 90, "format": "dd/MM/yyyy",
            "frame": {"x": 1000, "y": 1000, "w": 20000, "h": 5000}
        }))
        .expect("date");
        assert!(!honors_rotation(&date));
        assert_eq!(footprint(&date), date.common().frame);
    }

    #[test]
    fn a_rotated_hit_test_uses_the_physical_footprint() {
        let els = vec![rotated_element(Rotation::R90)];
        // The swapped footprint spans x 17.5..22.5 mm and y 12.5..32.5 mm.
        assert_eq!(
            hit_test(&els, um_to_px(Um(20_000)), um_to_px(Um(22_000))),
            Some(0)
        );
        // A point inside the old unrotated box (x 10..30, y 20..25) but outside
        // the swapped footprint is no longer a hit.
        assert_eq!(
            hit_test(&els, um_to_px(Um(15_000)), um_to_px(Um(22_000))),
            None
        );
    }

    #[test]
    fn resize_handles_and_deltas_map_back_through_the_quarter_turn() {
        assert_eq!(model_handle(Handle::E, Rotation::R90), Handle::N);
        assert_eq!(model_handle(Handle::S, Rotation::R90), Handle::E);
        assert_eq!(model_handle(Handle::N, Rotation::R180), Handle::S);
        assert_eq!(model_handle(Handle::W, Rotation::R270), Handle::N);
        assert_eq!(model_handle(Handle::Se, Rotation::R90), Handle::Ne);
        assert_eq!(model_handle(Handle::Nw, Rotation::R0), Handle::Nw);
        assert_eq!(model_delta(10.0, 0.0, Rotation::R0), (10.0, 0.0));
        assert_eq!(model_delta(10.0, 0.0, Rotation::R90), (0.0, -10.0));
        assert_eq!(model_delta(10.0, 0.0, Rotation::R180), (-10.0, 0.0));
        assert_eq!(model_delta(10.0, 0.0, Rotation::R270), (0.0, 10.0));
    }

    #[test]
    fn hit_test_returns_topmost_element() {
        let els = doc_with_rects();
        assert_eq!(
            hit_test(&els, um_to_px(Um(7000)), um_to_px(Um(7000))),
            Some(1)
        );
        assert_eq!(
            hit_test(&els, um_to_px(Um(1000)), um_to_px(Um(1000))),
            Some(0)
        );
        assert_eq!(
            hit_test(&els, um_to_px(Um(30000)), um_to_px(Um(30000))),
            None
        );
    }

    #[test]
    fn quarter_turn_rotation_wraps_both_ways() {
        assert_eq!(rotate_step(Rotation::R0, 1), Rotation::R90);
        assert_eq!(rotate_step(Rotation::R270, 1), Rotation::R0);
        assert_eq!(rotate_step(Rotation::R0, -1), Rotation::R270);
        assert_eq!(rotate_step(Rotation::R90, 4), Rotation::R90);
    }

    #[test]
    fn rotation_drag_snaps_to_the_nearest_quarter() {
        assert_eq!(rotation_for_drag(0.0, -50.0), Rotation::R0);
        assert_eq!(rotation_for_drag(50.0, 0.0), Rotation::R90);
        assert_eq!(rotation_for_drag(0.0, 50.0), Rotation::R180);
        assert_eq!(rotation_for_drag(-50.0, 0.0), Rotation::R270);
        // A small diagonal wobble still picks the nearest quarter.
        assert_eq!(rotation_for_drag(20.0, -40.0), Rotation::R0);
        assert_eq!(rotation_for_drag(40.0, -20.0), Rotation::R90);
    }
}
