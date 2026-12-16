//! Element safety: where a new element goes,
//! a barcode size that fits the label, which elements the engine cannot draw
//! (and why), and the one-click "Fit to label" repair.

use crate::safe_area::{self, area_of, clamp_frame};
use reyin_editor_core::{Command, Editor};
use reyin_model::geometry::Rect;
use reyin_model::label::{BarcodeElement, Element, LabelDocument};
use reyin_model::units::Um;
use reyin_render::ResolvedLabel;

/// The space left between a new element and the label edge or its neighbours.
const GRID_STEP_UM: i32 = 1_000;
/// Height assumed for a continuous label when looking for a free area.
const CONTINUOUS_HEIGHT_UM: i32 = 30_000;
/// Barcode module widths to try, widest first (micrometres).
const MODULES_UM: [i32; 5] = [250, 200, 170, 150, 130];
/// Resolutions a barcode must draw at: the default and the common 300 dpi head.
const CHECK_DPIS: [u16; 2] = [203, 300];

/// The label's drawable height; a continuous label grows with its content.
fn label_height(doc: &LabelDocument, extra: i32) -> i32 {
    match doc.media.size.length {
        Some(l) => l.0,
        None => {
            let bottom = doc
                .elements
                .iter()
                .map(|e| {
                    let f = e.common().frame;
                    f.y.0.saturating_add(f.h.0)
                })
                .max()
                .unwrap_or(0);
            CONTINUOUS_HEIGHT_UM.max(bottom.saturating_add(extra))
        }
    }
}

fn overlaps(a: (i32, i32, i32, i32), b: Rect) -> bool {
    let (ax, ay, aw, ah) = a;
    ax < b.x.0.saturating_add(b.w.0)
        && b.x.0 < ax.saturating_add(aw)
        && ay < b.y.0.saturating_add(b.h.0)
        && b.y.0 < ay.saturating_add(ah)
}

/// The top-left corner of the first area of `w` x `h` micrometres that is inside
/// the safe area and touches no existing element, scanning top to bottom, left to right.
pub(crate) fn first_free_spot(doc: &LabelDocument, w: i32, h: i32) -> Option<(i32, i32)> {
    let area = area_of(doc);
    let (left, top) = (area.x.0, area.y.0);
    let right = left + area.w.0;
    let bottom = (top + area.h.0).min(label_height(doc, h + 2 * top));
    let frames: Vec<Rect> = doc
        .elements
        .iter()
        .filter(|e| !e.common().hidden)
        .map(|e| {
            let c = e.common();
            crate::canvas::geometry::footprint_of(
                c.frame,
                c.rotation,
                crate::canvas::geometry::honors_rotation(e),
            )
        })
        .collect();
    let mut y = top;
    while y.saturating_add(h) <= bottom {
        let mut x = left;
        while x.saturating_add(w) <= right {
            if !frames.iter().any(|f| overlaps((x, y, w, h), *f)) {
                return Some((x, y));
            }
            x += GRID_STEP_UM;
        }
        y += GRID_STEP_UM;
    }
    None
}

/// Place `element` in the first free area, shrinking it (down to half its size)
/// when the full size has no free area, but only to a size where `draws` still
/// says it draws (a QR code or barcode must stay big enough). When nothing is
/// free it sits at the margin (on top of its neighbours), inside the safe area.
pub(crate) fn place_in_free_area(
    doc: &LabelDocument,
    element: &mut Element,
    draws: impl Fn(&Element) -> bool,
) -> Result<(), &'static str> {
    let common = element.common().frame;
    for percent in [100, 75, 50] {
        let w = (common.w.0 * percent / 100).max(1_000.min(common.w.0));
        let h = (common.h.0 * percent / 100).max(500.min(common.h.0));
        let Some((x, y)) = first_free_spot(doc, w, h) else {
            continue;
        };
        let mut candidate = element.clone();
        candidate.common_mut().frame = Rect {
            x: Um(x),
            y: Um(y),
            w: Um(w),
            h: Um(h),
        };
        if let Element::Line(line) = &mut candidate {
            line.x2 = Um(w);
        }
        if draws(&candidate) {
            *element = candidate;
            return Ok(());
        }
    }
    // Nowhere free: sit at the margin, inside the safe area, unless it would then be too small
    // to read (a QR code or barcode): refuse rather than add something that cannot be scanned.
    let mut candidate = element.clone();
    let fitted = clamp_frame(doc, element, common);
    candidate.common_mut().frame = fitted;
    safe_area::scale_text(&mut candidate, common, fitted);
    if let Element::Line(line) = &mut candidate {
        line.x2 = fitted.w;
    }
    if !draws(&candidate) {
        return Err(NO_ROOM);
    }
    *element = candidate;
    Ok(())
}

/// The message shown when a new element cannot be given a readable size inside the margins.
pub(crate) const NO_ROOM: &str =
    "There is no room for this inside the margins. Use a larger label or move something away.";

/// Whether `element`, alone on a label of the same size, draws at every checked
/// resolution. `Err` carries the engine's reason.
pub(crate) fn draws_alone(doc: &LabelDocument, element: &Element) -> Result<(), String> {
    let mut dpis = CHECK_DPIS.to_vec();
    if let reyin_model::media::DpiChoice::Fixed(d) = doc.media.dpi
        && !dpis.contains(&d.x)
    {
        dpis.push(d.x);
    }
    for dpi in dpis {
        draws_alone_at(doc, element, dpi)?;
    }
    Ok(())
}

/// The longest sample text; a longer `max_len` is a limit, not a typical value.
const SAMPLE_MAX: usize = 24;

/// Letters and digits alternating, `len` characters: no run of digits, so a Code 128 barcode cannot
/// pack it two digits to a bar group (which would draw about half as wide as a real SKU).
fn sample_text(len: usize) -> String {
    (0..len)
        .map(|i| {
            if i % 2 == 0 {
                (b'A' + (i / 2 % 26) as u8) as char
            } else {
                char::from(b'1' + (i / 2 % 9) as u8)
            }
        })
        .collect()
}

/// A value of the right kind for a variable that has no default, only to check that something draws.
/// The kinds with no sample (a Date with no rule, an Image, a QR payload) resolve to empty text when
/// they are optional with no value, which draws nothing and cannot fail; a Counter is assigned by the
/// engine.
fn sample_value(kind: &reyin_model::label::VariableKind) -> Option<serde_json::Value> {
    use reyin_model::label::VariableKind::{Boolean, Choice, Multiline, Number, Secret, Text};
    match kind {
        Text { max_len } | Multiline { max_len } => {
            let len = max_len.map_or(10, |n| n as usize).clamp(1, SAMPLE_MAX);
            Some(sample_text(len).into())
        }
        Secret { .. } => Some(sample_text(10).into()),
        Number { .. } => Some(1234.into()),
        Boolean => Some(true.into()),
        Choice { options } => options.first().map(|o| o.as_str().into()),
        _ => None,
    }
}

fn draws_alone_at(doc: &LabelDocument, element: &Element, dpi: u16) -> Result<(), String> {
    let mut solo = doc.clone();
    solo.elements = vec![element.clone()];
    // The element may hold `{{variable}}` placeholders, so the declarations stay. What is lifted is
    // the need for a value: a required variable with no default would fail the draw of an element
    // that does not even use it, so each one with no default gets a short sample of its kind.
    for variable in &mut solo.variables {
        variable.required = false;
        if variable.default.is_none() {
            variable.default = sample_value(&variable.kind);
        }
    }
    let ed = Editor::new(solo);
    let resolved = crate::resolve_at(&ed, Some(dpi))?;
    crate::render_preview(&resolved).map(|_| ())
}

/// Set the widest module width at which the barcode draws inside its frame.
/// `false` when even the narrowest does not (the data is too long for the label).
pub(crate) fn fit_barcode_module(doc: &LabelDocument, barcode: &mut BarcodeElement) -> bool {
    for module in MODULES_UM {
        barcode.module_um = Um(module);
        if draws_alone(doc, &Element::Barcode(barcode.clone())).is_ok() {
            return true;
        }
    }
    false
}

/// The message shown when a barcode cannot fit at any module width.
pub(crate) const BARCODE_TOO_LONG: &str =
    "This barcode is too long for this label. Use a wider label or shorter data.";

/// Strip the engine's wrapper and the element id from an error, leaving the reason.
fn reason_of(error: &str, id: &str) -> String {
    let text = error.strip_prefix("invalid document: ").unwrap_or(error);
    let text = text
        .strip_prefix(id)
        .and_then(|t| t.strip_prefix(": "))
        .unwrap_or(text);
    text.to_string()
}

/// Which elements the engine cannot draw, with its reason for each. Empty when
/// every element draws on its own (so a failure comes from the label itself).
pub(crate) fn failing_elements(resolved: &ResolvedLabel) -> Vec<(String, String)> {
    let dpi = match resolved.media.dpi {
        reyin_model::media::DpiChoice::Fixed(d) => d.x,
        _ => 203,
    };
    resolved
        .elements
        .iter()
        .filter_map(|element| {
            let id = element.common().id.clone();
            draws_alone_at(resolved, element, dpi)
                .err()
                .map(|e| (id.clone(), reason_of(&e, &id)))
        })
        .collect()
}

/// A copy of the label without the elements named in `failing`.
pub(crate) fn without_failing(
    resolved: &ResolvedLabel,
    failing: &[(String, String)],
) -> ResolvedLabel {
    let mut kept = resolved.clone();
    kept.elements
        .retain(|e| !failing.iter().any(|(id, _)| *id == e.common().id));
    kept
}

/// Slide a pasted or duplicated element back inside the safe area (it is offset from
/// its source, so it could hang off an edge). Position only; size is kept unless
/// larger than the area. Does nothing when it is already inside.
pub(crate) fn keep_inside(editor: &mut Editor, index: usize) {
    let doc = editor.document();
    let Some(element) = doc.elements.get(index) else {
        return;
    };
    let frame = element.common().frame;
    let fixed = clamp_frame(doc, element, frame);
    if fixed == frame {
        return;
    }
    if (fixed.w, fixed.h) == (frame.w, frame.h) {
        let _ = editor.set_frame(index, fixed);
    } else {
        let _ = fit_to_label(editor, index);
    }
}

/// The "Fit to label" repair for the element at `index`: clamp its frame into
/// the label and, for a barcode, widen it across the label and pick the widest
/// module that fits. One undo step. `Err` says why the element still cannot
/// draw (for example, data too long for this label).
pub(crate) fn fit_to_label(editor: &mut Editor, index: usize) -> Result<(), String> {
    let doc = editor.document().clone();
    let mut element = doc
        .elements
        .get(index)
        .cloned()
        .ok_or_else(|| "That element is gone.".to_string())?;
    let honors = crate::canvas::geometry::honors_rotation(&element);
    let rotation = element.common().rotation;
    let frame = element.common().frame;
    let foot = crate::canvas::geometry::footprint_of(frame, rotation, honors);
    let foot_ok = safe_area::clamp(area_of(&doc), foot);
    let turned = foot.w != frame.w;
    let old_frame = element.common().frame;
    element.common_mut().frame = if turned {
        // A quarter turn: fit the footprint, then give the frame back its own axes.
        let (w, h) = (foot_ok.h, foot_ok.w);
        Rect {
            x: Um(foot_ok.x.0 + (foot_ok.w.0 - w.0) / 2),
            y: Um(foot_ok.y.0 + (foot_ok.h.0 - h.0) / 2),
            w,
            h,
        }
    } else {
        foot_ok
    };
    let new_frame = element.common().frame;
    safe_area::scale_text(&mut element, old_frame, new_frame);
    if let Element::Barcode(barcode) = &mut element
        && !turned
    {
        // Use the full safe width, keeping the element's height.
        let area = area_of(&doc);
        barcode.common.frame.x = area.x;
        barcode.common.frame.w = area.w;
        if !fit_barcode_module(&doc, barcode) {
            return Err(BARCODE_TOO_LONG.to_string());
        }
    }
    if let Element::Barcode(barcode) = &mut element
        && turned
        && !fit_barcode_module(&doc, barcode)
    {
        return Err(BARCODE_TOO_LONG.to_string());
    }
    let id = element.common().id.clone();
    draws_alone(&doc, &element).map_err(|e| reason_of(&e, &id))?;
    editor
        .apply(Command::UpdateElement { index, element })
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::palette::{KINDS, Kind, add};

    fn doc(w: i32, l: i32) -> LabelDocument {
        let mut d = crate::test_label_document(w, l);
        d.elements.clear();
        d
    }

    #[test]
    fn every_kind_inserts_into_a_drawable_document_on_common_labels() {
        for (w, l) in [(25_000, 25_000), (40_000, 30_000), (100_000, 150_000)] {
            let mut ed = Editor::new(doc(w, l));
            for (kind, name, _) in KINDS {
                let i = add(&mut ed, kind).unwrap_or_else(|| panic!("{name} on {w}x{l}"));
                let f = ed.document().elements[i].common().frame;
                assert!(f.x.0 >= 0 && f.y.0 >= 0, "{name} inside {w}x{l}");
                assert!(
                    f.x.0 + f.w.0 <= w && f.y.0 + f.h.0 <= l,
                    "{name} fits {w}x{l}"
                );
                let resolved = crate::resolve_at(&ed, None).expect("resolves");
                crate::render_preview(&resolved)
                    .unwrap_or_else(|e| panic!("{name} on {w}x{l} after insert: {e}"));
            }
        }
    }

    #[test]
    fn a_qr_code_is_never_squeezed_below_a_readable_size_inside_the_margins() {
        // 8 mm square: the safe area is 6 mm, too small for a scannable QR code.
        let mut ed = Editor::new(doc(8_000, 8_000));
        let before = ed.document().elements.len();
        let refused = crate::palette::try_add(&mut ed, Kind::Qr);
        assert!(refused.is_err(), "{refused:?}");
        assert_eq!(ed.document().elements.len(), before, "nothing was added");
    }

    #[test]
    fn text_then_barcode_on_25_mm_draws() {
        let mut ed = Editor::new(doc(25_000, 25_000));
        add(&mut ed, Kind::Text).expect("text");
        add(&mut ed, Kind::Barcode).expect("barcode");
        let resolved = crate::resolve_at(&ed, None).expect("resolves");
        crate::render_preview(&resolved).expect("draws");
        // And at 300 dpi.
        let resolved = crate::resolve_at(&ed, Some(300)).expect("resolves");
        crate::render_preview(&resolved).expect("draws at 300 dpi");
    }

    #[test]
    fn new_elements_land_in_free_areas_not_on_each_other() {
        let mut ed = Editor::new(doc(100_000, 150_000));
        let a = add(&mut ed, Kind::Text).expect("a");
        let b = add(&mut ed, Kind::Qr).expect("b");
        let c = add(&mut ed, Kind::Rect).expect("c");
        let frames: Vec<Rect> = [a, b, c]
            .iter()
            .map(|i| ed.document().elements[*i].common().frame)
            .collect();
        for (i, f) in frames.iter().enumerate() {
            for (j, g) in frames.iter().enumerate() {
                if i != j {
                    assert!(!overlaps((f.x.0, f.y.0, f.w.0, f.h.0), *g), "{i} vs {j}");
                }
            }
        }
    }

    #[test]
    fn a_barcode_too_long_for_a_tiny_label_is_refused_not_inserted() {
        let mut ed = Editor::new(doc(8_000, 8_000));
        let before = ed.document().elements.len();
        assert!(add(&mut ed, Kind::Barcode).is_none());
        assert_eq!(ed.document().elements.len(), before);
    }

    fn too_wide_barcode_editor() -> Editor {
        let mut ed = Editor::new(doc(25_000, 25_000));
        let i = add(&mut ed, Kind::Barcode).expect("barcode");
        let Element::Barcode(mut b) = ed.document().elements[i].clone() else {
            panic!("barcode")
        };
        b.module_um = Um(500);
        b.common.frame.w = Um(20_000);
        ed.apply(Command::UpdateElement {
            index: i,
            element: Element::Barcode(b),
        })
        .expect("update");
        ed
    }

    #[test]
    fn a_draw_error_leaves_the_other_elements_visible_and_names_the_bad_one() {
        let mut ed = too_wide_barcode_editor();
        add(&mut ed, Kind::Rect).expect("rect");
        let resolved = crate::resolve_at(&ed, None).expect("resolves");
        assert!(
            crate::render_preview(&resolved).is_err(),
            "whole label fails"
        );
        let failing = failing_elements(&resolved);
        assert_eq!(failing.len(), 1, "{failing:?}");
        assert!(failing[0].1.contains("dots wide"), "{}", failing[0].1);
        let rest = without_failing(&resolved, &failing);
        assert_eq!(rest.elements.len(), 1);
        crate::render_preview(&rest).expect("the valid elements still draw");
    }

    #[test]
    fn fit_to_label_repairs_the_failing_barcode_in_one_undo_step() {
        let mut ed = too_wide_barcode_editor();
        fit_to_label(&mut ed, 0).expect("fits");
        let resolved = crate::resolve_at(&ed, None).expect("resolves");
        crate::render_preview(&resolved).expect("draws after fit");
        assert!(ed.undo().is_some(), "one step undoes the fit");
        let resolved = crate::resolve_at(&ed, None).expect("resolves");
        assert!(crate::render_preview(&resolved).is_err(), "back to failing");
    }

    /// Product / price with its barcode bound to `{{sku}}`, the way the template ships it.
    fn product_price_editor() -> (Editor, usize) {
        let doc = reyin_templates::builtin::get("builtin:product-price").expect("template");
        let index = doc
            .elements
            .iter()
            .position(|e| matches!(e, Element::Barcode(_)))
            .expect("a barcode");
        (Editor::new(doc), index)
    }

    #[test]
    fn a_barcode_bound_to_a_variable_still_fits_in_its_template() {
        let (mut ed, index) = product_price_editor();
        let Element::Barcode(barcode) = &ed.document().elements[index] else {
            unreachable!()
        };
        assert!(barcode.data.contains("{{"), "{}", barcode.data);
        let mut barcode = barcode.clone();
        assert!(fit_barcode_module(ed.document(), &mut barcode));
        fit_to_label(&mut ed, index).expect("no unknown variable");
        // The module chosen from a sample still draws a real alphanumeric value.
        let Element::Barcode(fitted) = &ed.document().elements[index] else {
            unreachable!()
        };
        let mut real = fitted.clone();
        real.data = "SKU-100234".into();
        assert!(draws_alone(ed.document(), &Element::Barcode(real)).is_ok());
    }

    #[test]
    fn fit_to_label_clamps_an_element_hanging_off_the_label() {
        let mut ed = Editor::new(doc(25_000, 25_000));
        let i = add(&mut ed, Kind::Rect).expect("rect");
        let mut el = ed.document().elements[i].clone();
        el.common_mut().frame = Rect {
            x: Um(20_000),
            y: Um(-3_000),
            w: Um(40_000),
            h: Um(9_000),
        };
        ed.apply(Command::UpdateElement {
            index: i,
            element: el,
        })
        .expect("update");
        fit_to_label(&mut ed, i).expect("fits");
        let f = ed.document().elements[i].common().frame;
        assert!(f.x.0 >= 0 && f.y.0 >= 0 && f.x.0 + f.w.0 <= 25_000);
    }

    #[test]
    fn a_rotated_neighbour_blocks_its_turned_footprint() {
        let mut ed = Editor::new(doc(100_000, 100_000));
        let i = add(&mut ed, Kind::Rect).expect("rect");
        let mut el = ed.document().elements[i].clone();
        el.common_mut().frame = Rect {
            x: Um(1_000),
            y: Um(1_000),
            w: Um(20_000),
            h: Um(6_000),
        };
        el.common_mut().rotation = reyin_model::geometry::Rotation::R90;
        ed.apply(Command::UpdateElement {
            index: i,
            element: el,
        })
        .expect("update");
        let j = add(&mut ed, Kind::Rect).expect("second");
        let a = crate::canvas::geometry::footprint_of(
            ed.document().elements[i].common().frame,
            reyin_model::geometry::Rotation::R90,
            true,
        );
        let b = ed.document().elements[j].common().frame;
        assert!(!overlaps((b.x.0, b.y.0, b.w.0, b.h.0), a));
    }

    #[test]
    fn fit_to_label_reports_a_missing_element() {
        let mut ed = Editor::new(doc(25_000, 25_000));
        assert!(fit_to_label(&mut ed, 3).is_err());
    }

    #[test]
    fn a_duplicate_at_the_edge_is_pulled_back_inside() {
        let mut ed = Editor::new(doc(25_000, 25_000));
        let i = add(&mut ed, Kind::Rect).expect("rect");
        let mut el = ed.document().elements[i].clone();
        el.common_mut().frame = Rect {
            x: Um(15_000),
            y: Um(15_000),
            w: Um(10_000),
            h: Um(10_000),
        };
        ed.apply(Command::UpdateElement {
            index: i,
            element: el,
        })
        .expect("update");
        let mut sel = None;
        assert!(crate::actions::layers::duplicate(&mut ed, &mut sel, i));
        let f = ed.document().elements[sel.expect("selected")]
            .common()
            .frame;
        assert!(f.x.0 + f.w.0 <= 25_000 && f.y.0 + f.h.0 <= 25_000, "{f:?}");
    }

    #[test]
    fn reasons_drop_the_wrapper_and_the_id() {
        assert_eq!(
            reason_of(
                "invalid document: bc: barcode is 198 dots wide, frame is 184",
                "bc"
            ),
            "barcode is 198 dots wide, frame is 184"
        );
    }
}
