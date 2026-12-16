//! QR auto-resize: when a QR element's content or error correction changes, grow
//! its square frame (never past the label) so the symbol fits, using the same fit
//! rule as the renderer (`reyin_qr::fit`).
//!
//! The requested error correction is tried first. If the payload only fits at a
//! weaker level, that is accepted (the renderer then warns that it may not scan).
//! Only a payload that fits at no level even at the largest square the label allows
//! is refused.

use reyin_model::label::{Ecc, Element, QrElement};
use reyin_model::units::{Dots, Dpi, Um};
use reyin_qr::{FitRequest, FitResult};

use crate::{Command, EditError, Editor};

/// The most bytes any QR code holds (version 40, ECC L).
const MAX_QR_BYTES: usize = 2953;

/// What an auto-fit did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QrFit {
    /// The frame side (µm) after the change.
    pub side: Um,
    /// Whether the frame had to grow (or move to stay on the label).
    pub resized: bool,
    /// The level the symbol will be drawn at.
    pub ecc_used: Ecc,
    /// The level that was asked for.
    pub ecc_requested: Ecc,
}

impl QrFit {
    /// The symbol is drawn at a weaker level than requested.
    pub fn fell_back(&self) -> bool {
        self.ecc_used < self.ecc_requested
    }
}

/// Why a QR change was refused.
#[derive(Debug, thiserror::Error)]
pub enum QrFitError {
    /// The element is not a QR code.
    #[error("that element is not a QR code")]
    NotQr,
    /// The payload is not valid.
    #[error("{0}")]
    Invalid(String),
    /// More bytes than any QR code holds.
    #[error("this content is too long for any QR code ({bytes} bytes; the limit is 2953)")]
    TooLong {
        /// Payload size in bytes.
        bytes: usize,
    },
    /// Too much content for the largest symbol the label can hold (already tried at
    /// the lowest error correction).
    #[error(
        "this content does not fit even at the full label size ({max_mm} mm square, lowest error correction). \
         Shorten it or use a bigger label"
    )]
    TooLarge {
        /// Side of the largest square that fits the label, in millimetres.
        max_mm: u32,
    },
    /// The edit itself failed.
    #[error(transparent)]
    Edit(#[from] EditError),
}

fn to_qr_ecc(e: Ecc) -> reyin_qr::Ecc {
    match e {
        Ecc::L => reyin_qr::Ecc::L,
        Ecc::M => reyin_qr::Ecc::M,
        Ecc::Q => reyin_qr::Ecc::Q,
        Ecc::H => reyin_qr::Ecc::H,
    }
}

fn from_qr_ecc(e: reyin_qr::Ecc) -> Ecc {
    match e {
        reyin_qr::Ecc::L => Ecc::L,
        reyin_qr::Ecc::M => Ecc::M,
        reyin_qr::Ecc::Q => Ecc::Q,
        reyin_qr::Ecc::H => Ecc::H,
    }
}

/// The level a payload fits at inside `area` dots, if any.
fn fit_at(el: &QrElement, payload: &reyin_qr::Payload, area: (u32, u32), dpi: Dpi) -> Option<Ecc> {
    let data = payload.serialize_bytes();
    let encoded = reyin_qr::EncodedPayload {
        eci_utf8: !data.is_ascii(),
        data,
    };
    let mut req = FitRequest::new(encoded, (Dots(area.0), Dots(area.1)), dpi);
    req.ecc_min = to_qr_ecc(el.ecc);
    req.min_module = Um(el.min_module_um.0.max(reyin_model::label::QR_MIN_MODULE_UM));
    req.version = el.version;
    req.structured = Some(payload.clone());
    match reyin_qr::fit(&req) {
        FitResult::Fits { ecc, .. } => Some(from_qr_ecc(ecc)),
        _ => None,
    }
}

fn dots_of(um: i32, dpi: u16) -> u32 {
    (i64::from(um) * i64::from(dpi) / 25_400).max(0) as u32
}

fn um_of(dots: u32, dpi: u16) -> i32 {
    // Rounded up so the frame never holds fewer dots than were fitted.
    ((i64::from(dots) * 25_400 + i64::from(dpi) - 1) / i64::from(dpi)).min(i64::from(i32::MAX))
        as i32
}

/// Plan the frame for `el` (with its payload and ECC already set to the new values).
/// Returns the new frame and the level used.
fn plan(
    el: &QrElement,
    label_w: i32,
    label_l: Option<i32>,
    dpi: Dpi,
    exact: bool,
) -> Result<(reyin_model::geometry::Rect, Ecc), QrFitError> {
    let payload: reyin_qr::Payload = serde_json::from_value(el.payload.clone())
        .map_err(|e| QrFitError::Invalid(format!("QR content: {e}")))?;
    if let Some(issue) = payload
        .validate()
        .iter()
        .find(|i| matches!(i.severity, reyin_qr::Severity::Error))
    {
        return Err(QrFitError::Invalid(format!(
            "QR content: {}",
            issue.message
        )));
    }
    let bytes = payload.serialize_bytes().len();
    if bytes > MAX_QR_BYTES {
        return Err(QrFitError::TooLong { bytes });
    }
    let d = dpi.x.min(dpi.y);
    let frame = el.common.frame;
    let want = el.ecc;

    // Fits as it is, at the requested level: change nothing. With `exact` (the dot size
    // was chosen on purpose) the square is sized to hold the content at that dot size,
    // growing or shrinking, so the smallest feasible side is searched from zero.
    let current = (dots_of(frame.w.0, dpi.x), dots_of(frame.h.0, dpi.y));
    if !exact && fit_at(el, &payload, current, dpi) == Some(want) {
        return Ok((frame, want));
    }

    let max_um = label_l.map_or(label_w, |l| label_w.min(l));
    let hi = dots_of(max_um, d);
    let lo = if exact {
        0
    } else {
        dots_of(frame.w.0.max(frame.h.0), d).min(hi)
    };
    let square = |s: u32| fit_at(el, &payload, (s, s), dpi);
    // Smallest side in lo..=hi where `ok` holds, assuming a bigger area never fits worse.
    let smallest = |ok: &dyn Fn(Option<Ecc>) -> bool| -> Option<u32> {
        if !ok(square(hi)) {
            return None;
        }
        let (mut a, mut b) = (lo, hi);
        while a < b {
            let mid = a + (b - a) / 2;
            if ok(square(mid)) {
                b = mid;
            } else {
                a = mid + 1;
            }
        }
        Some(a)
    };
    let side = smallest(&|f| f == Some(want))
        .or_else(|| smallest(&|f| f.is_some()))
        .ok_or(QrFitError::TooLarge {
            max_mm: (max_um / 1000).max(0) as u32,
        })?;
    let used = square(side).unwrap_or(want);
    let mut side_um = um_of(side, d);
    if !exact && side == lo {
        // Never shrink the long side through dot rounding.
        side_um = side_um.max(frame.w.0.max(frame.h.0));
    }
    let side_um = side_um.min(max_um);
    let mut out = frame;
    out.w = Um(side_um);
    out.h = Um(side_um);
    // Stay on the label.
    out.x = Um(out.x.0.min(label_w - side_um).max(0));
    if let Some(l) = label_l {
        out.y = Um(out.y.0.min(l - side_um).max(0));
    }
    out.y = Um(out.y.0.max(0));
    Ok((out, used))
}

/// Whether a payload fills any field from the label's values (`{{name}}`).
fn fills_from_values(payload: &serde_json::Value) -> bool {
    match payload {
        serde_json::Value::String(s) => s.contains("{{"),
        serde_json::Value::Array(items) => items.iter().any(fills_from_values),
        serde_json::Value::Object(fields) => fields.values().any(fills_from_values),
        _ => false,
    }
}

impl Editor {
    /// Plan `el`'s frame on this label. A payload that fills fields from the label's values
    /// (the Wi-Fi template's network name and password, say) is planned with those values
    /// filled in, so the square fits what prints. While the code cannot be made yet (a value
    /// is still empty, or the label does not resolve), the frame stays as it is; the canvas
    /// says what is missing.
    fn plan_qr(
        &self,
        el: &QrElement,
        dpi: Dpi,
        exact: bool,
    ) -> Result<(reyin_model::geometry::Rect, Ecc), QrFitError> {
        self.plan_qr_in(self.document(), self.variables(), el, dpi, exact)
    }

    /// [`Editor::plan_qr`] on a candidate label and values (an edit not applied yet).
    pub(crate) fn plan_qr_in(
        &self,
        document: &reyin_model::label::LabelDocument,
        values: &crate::DataRecord,
        el: &QrElement,
        dpi: Dpi,
        exact: bool,
    ) -> Result<(reyin_model::geometry::Rect, Ecc), QrFitError> {
        let media = &document.media;
        let (w, l) = (media.size.width.0, media.size.length.map(|l| l.0));
        if !fills_from_values(&el.payload) {
            return plan(el, w, l, dpi, exact);
        }
        let keep = Ok((el.common.frame, el.ecc));
        let Some(filled) = self.filled_qr(document, values, el) else {
            return keep;
        };
        match plan(&filled, w, l, dpi, exact) {
            Err(QrFitError::Invalid(_)) => keep,
            other => other,
        }
    }

    /// `el` as it prints: `document` resolved with `el` in place of the element with its
    /// id, using `values`. The filled payload may hold a secret; it lives only for this plan.
    fn filled_qr(
        &self,
        document: &reyin_model::label::LabelDocument,
        values: &crate::DataRecord,
        el: &QrElement,
    ) -> Option<QrElement> {
        let mut probe = document.clone();
        let slot = (probe.elements.iter_mut()).find(|e| e.common().id == el.common.id)?;
        *slot = Element::Qr(el.clone());
        let (labels, _) = self
            .resolve_document(&probe, values, &crate::DataRecord::new(), 1)
            .ok()?;
        let label = labels.into_iter().next()?;
        label.document.elements.into_iter().find_map(|e| match e {
            Element::Qr(q) if q.common.id == el.common.id => Some(q),
            _ => None,
        })
    }

    /// After the label's resolution changed: refit every QR element to the new
    /// resolution and bring text sizes within what the renderer accepts there.
    /// Returns how many elements were adjusted (each is one undoable step).
    pub fn refit_for_dpi(&mut self, printer_dpi: Option<u16>) -> usize {
        let mut changed = 0;
        let dpi = crate::effective_dpi(self.document().media.dpi, printer_dpi);
        let max_pt = crate::max_text_size_pt(dpi.y);
        for index in 0..self.document().elements.len() {
            match self.document().elements[index].clone() {
                Element::Qr(q) => {
                    if let Ok((frame, _)) = self.plan_qr(&q, dpi, false)
                        && frame != q.common.frame
                        && self.update_qr(index, None, None, printer_dpi).is_ok()
                    {
                        changed += 1;
                    }
                }
                Element::Text(t) if t.size_pt > max_pt => {
                    let patch = crate::ElementPatch::TextStyle {
                        size_pt: max_pt,
                        weight: t.weight,
                        italic: t.italic,
                    };
                    if self.apply(Command::PatchElement { index, patch }).is_ok() {
                        changed += 1;
                    }
                }
                _ => {}
            }
        }
        changed
    }

    /// Change a QR element's content and/or error correction (`None` keeps it),
    /// growing its square frame if needed so it fits. `printer_dpi` is the selected
    /// printer's resolution, used when the label does not fix its own (203 when
    /// neither is known). One undo step. When the
    /// content cannot fit even at the full label size nothing changes.
    pub fn update_qr(
        &mut self,
        index: usize,
        payload: Option<serde_json::Value>,
        ecc: Option<Ecc>,
        printer_dpi: Option<u16>,
    ) -> Result<QrFit, QrFitError> {
        let Some(Element::Qr(old)) = self.document().elements.get(index) else {
            return Err(QrFitError::NotQr);
        };
        let mut el = old.clone();
        if let Some(p) = payload {
            el.payload = p;
        }
        if let Some(e) = ecc {
            el.ecc = e;
        }
        // Writing back a legacy sub-floor value would keep the document invalid
        // while the fit planned at the floor; store the floor value instead.
        el.min_module_um = Um(el.min_module_um.0.max(reyin_model::label::QR_MIN_MODULE_UM));
        let dpi = crate::effective_dpi(self.document().media.dpi, printer_dpi);
        let before = old.common.frame;
        let (frame, used) = self.plan_qr(&el, dpi, false)?;
        let want = el.ecc;
        el.common.frame = frame;
        self.apply(Command::UpdateElement {
            index,
            element: Element::Qr(el),
        })?;
        Ok(QrFit {
            side: frame.w,
            resized: frame != before,
            ecc_used: used,
            ecc_requested: want,
        })
    }
    /// Set a QR element's dot size (the smallest module, in micrometres) and size its
    /// square to match: the symbol is drawn with modules of exactly that size, so the
    /// square grows or shrinks (the top-left corner stays, kept on the label). Refuses a
    /// size below the floor, and a dot size that does not fit the label (nothing
    /// changes). One undo step.
    pub fn set_qr_dot_size(
        &mut self,
        index: usize,
        min_module_um: Um,
        printer_dpi: Option<u16>,
    ) -> Result<QrFit, QrFitError> {
        let Some(Element::Qr(old)) = self.document().elements.get(index) else {
            return Err(QrFitError::NotQr);
        };
        if min_module_um.0 < reyin_model::label::QR_MIN_MODULE_UM {
            return Err(QrFitError::Invalid(format!(
                "dot size must be at least {} mm",
                f64::from(reyin_model::label::QR_MIN_MODULE_UM) / 1000.0
            )));
        }
        let mut el = old.clone();
        el.min_module_um = min_module_um;
        let dpi = crate::effective_dpi(self.document().media.dpi, printer_dpi);
        let before = old.common.frame;
        let (frame, used) = self.plan_qr(&el, dpi, true)?;
        let want = el.ecc;
        el.common.frame = frame;
        self.apply(Command::UpdateElement {
            index,
            element: Element::Qr(el),
        })?;
        Ok(QrFit {
            side: frame.w,
            resized: frame != before,
            ecc_used: used,
            ecc_requested: want,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn label_doc(w: i32, l: i32, element: serde_json::Value) -> reyin_model::label::LabelDocument {
        reyin_model::label::LabelDocument::from_json_slice(
            serde_json::json!({
                "schemaVersion": 1, "id": "01J8PK2R0V0A1B2C3D4E5FGH6J", "name": "t",
                "media": {"size": if l == 0 { serde_json::json!({"width": w}) } else { serde_json::json!({"width": w, "length": l}) }, "kind": "die-cut", "dpi": "use-printer"},
                "meta": {"created": "2026-01-01T00:00:00Z", "modified": "2026-01-01T00:00:00Z"},
                "elements": [element]
            })
            .to_string()
            .as_bytes(),
        )
        .expect("label parses")
    }

    fn qr_json(side: i32) -> serde_json::Value {
        serde_json::json!({
            "type": "qr", "id": "q", "frame": {"x": 2000, "y": 2000, "w": side, "h": side},
            "payload": {"format": "text", "text": "hi"}, "ecc": "M", "minModuleUm": 400
        })
    }

    fn text_payload(n: usize) -> serde_json::Value {
        let text: String = (0..n)
            .map(|i| char::from(b'a' + ((i * 7 + i / 3) % 26) as u8))
            .collect();
        serde_json::json!({"format": "text", "text": text})
    }

    #[test]
    fn short_content_keeps_the_frame() {
        let mut ed = Editor::new(label_doc(100_000, 150_000, qr_json(20_000)));
        let fit = ed
            .update_qr(0, Some(text_payload(20)), None, None)
            .expect("fits");
        assert!(!fit.resized);
        assert_eq!(fit.ecc_used, Ecc::M);
    }

    #[test]
    fn the_dot_size_sets_the_size_of_the_square() {
        let mut ed = Editor::new(label_doc(100_000, 150_000, qr_json(30_000)));
        let side = |ed: &Editor| ed.document().elements[0].common().frame.w.0;
        // 0.40 mm modules: a 29-module symbol is 116 dots, 14.5 mm at 203 dpi.
        let fit = ed.set_qr_dot_size(0, Um(400), None).expect("0.40 mm");
        assert!(fit.resized);
        let small = side(&ed);
        assert!((14_000..=15_000).contains(&small), "{small}");
        // A bigger dot makes a bigger square (5 dots = 0.625 mm: about 18.3 mm)...
        ed.set_qr_dot_size(0, Um(600), None).expect("0.60 mm");
        let big = side(&ed);
        assert!(big > small && (18_000..=19_000).contains(&big), "{big}");
        // ...and going back shrinks it again; frame stays square and on the label.
        ed.set_qr_dot_size(0, Um(400), None).expect("back");
        assert_eq!(side(&ed), small);
        let f = ed.document().elements[0].common().frame;
        assert_eq!(f.w, f.h);
        assert!(f.x.0 + f.w.0 <= 100_000 && f.y.0 + f.h.0 <= 150_000);
        // One undo step per change.
        ed.undo();
        assert_eq!(side(&ed), big);
    }

    #[test]
    fn a_dot_size_that_does_not_fit_or_is_below_the_floor_changes_nothing() {
        let mut ed = Editor::new(label_doc(10_000, 10_000, qr_json(8_000)));
        let before = ed.document().elements[0].common().frame;
        // 1 mm modules need at least 29 mm: the label is 10 mm.
        assert!(matches!(
            ed.set_qr_dot_size(0, Um(1_000), None),
            Err(QrFitError::TooLarge { .. })
        ));
        // Below the 0.40 mm floor is refused with its reason.
        let err = ed
            .set_qr_dot_size(0, Um(300), None)
            .expect_err("below floor");
        assert!(err.to_string().contains("0.4"), "{err}");
        assert_eq!(ed.document().elements[0].common().frame, before);
    }

    #[test]
    fn long_content_grows_the_square_and_stays_on_the_label() {
        let mut ed = Editor::new(label_doc(100_000, 150_000, qr_json(20_000)));
        let fit = ed
            .update_qr(0, Some(text_payload(1200)), None, None)
            .expect("fits after growing");
        assert!(fit.resized);
        assert!(fit.side.0 > 20_000 && fit.side.0 <= 100_000);
        let f = ed.document().elements[0].common().frame;
        assert_eq!(f.w, f.h);
        assert!(f.x.0 >= 0 && f.x.0 + f.w.0 <= 100_000);
        assert!(f.y.0 >= 0 && f.y.0 + f.h.0 <= 150_000);
        // One undo step restores payload and frame together.
        ed.undo();
        let Element::Qr(q) = &ed.document().elements[0] else {
            panic!("qr")
        };
        assert_eq!(q.common.frame.w, Um(20_000));
    }

    #[test]
    fn falls_back_to_a_weaker_level_when_only_that_fits() {
        // 2300 bytes need L on a 100 mm wide label at 203 dpi (3 dot modules minimum).
        let mut ed = Editor::new(label_doc(100_000, 150_000, qr_json(20_000)));
        let fit = ed
            .update_qr(0, Some(text_payload(2300)), Some(Ecc::H), None)
            .expect("fits at a weaker level");
        assert!(fit.fell_back(), "{fit:?}");
    }

    #[test]
    fn content_too_large_for_the_label_is_refused_and_changes_nothing() {
        let mut ed = Editor::new(label_doc(30_000, 30_000, qr_json(20_000)));
        let before = ed.document().clone();
        let err = ed
            .update_qr(0, Some(text_payload(1200)), None, None)
            .expect_err("too large");
        assert!(matches!(err, QrFitError::TooLarge { .. }), "{err}");
        assert_eq!(ed.document(), &before);
    }

    #[test]
    fn a_wide_frame_never_shrinks_and_the_result_draws() {
        let mut el = qr_json(20_000);
        el["frame"] = serde_json::json!({"x": 2000, "y": 2000, "w": 40_000, "h": 20_000});
        let mut ed = Editor::new(label_doc(100_000, 150_000, el));
        let fit = ed
            .update_qr(0, Some(text_payload(300)), None, None)
            .expect("fits");
        assert!(fit.side.0 >= 40_000 || !fit.resized);
        let f = ed.document().elements[0].common().frame;
        assert!(f.w.0 >= 40_000 && f.h.0 >= 20_000);
        let grown = ed
            .update_qr(0, Some(text_payload(1700)), None, None)
            .expect("grows");
        assert!(grown.resized);
    }

    #[test]
    fn a_continuous_roll_does_not_pull_the_frame_up() {
        let doc = label_doc(60_000, 0, {
            let mut el = qr_json(20_000);
            el["frame"]["y"] = serde_json::json!(200_000);
            el
        });
        let mut ed = Editor::new(doc);
        ed.update_qr(0, Some(text_payload(600)), None, None)
            .expect("fits");
        assert_eq!(ed.document().elements[0].common().frame.y, Um(200_000));
    }

    #[test]
    fn content_over_the_largest_symbol_says_so() {
        let mut ed = Editor::new(label_doc(150_000, 150_000, qr_json(20_000)));
        let err = ed
            .update_qr(0, Some(text_payload(3500)), None, None)
            .expect_err("too long");
        assert!(err.to_string().contains("2953"), "{err}");
    }

    #[test]
    fn the_printer_resolution_changes_the_size_and_a_fixed_label_resolution_wins() {
        let side_at = |printer: Option<u16>, fixed: Option<u16>| {
            let mut ed = Editor::new(label_doc(100_000, 150_000, qr_json(10_000)));
            if let Some(d) = fixed {
                ed.set_dpi_choice(reyin_model::media::DpiChoice::Fixed(Dpi::square(d)));
            }
            ed.update_qr(0, Some(text_payload(600)), None, printer)
                .expect("fits")
                .side
                .0
        };
        // More dots per inch means each module is smaller in millimetres.
        assert!(side_at(Some(300), None) < side_at(None, None));
        assert!(side_at(None, None) < side_at(Some(150), None));
        // A resolution fixed on the label beats the printer's.
        assert_eq!(side_at(Some(300), Some(203)), side_at(None, None));
    }

    #[test]
    fn a_new_resolution_refits_qr_codes_and_clamps_big_text() {
        let mut ed = Editor::new(label_doc(100_000, 150_000, qr_json(30_000)));
        ed.update_qr(0, Some(text_payload(300)), None, None)
            .expect("fits");
        // Nothing to do at the same resolution.
        assert_eq!(ed.refit_for_dpi(None), 0);
        ed.set_dpi_choice(reyin_model::media::DpiChoice::Fixed(Dpi::square(600)));
        assert_eq!(
            ed.refit_for_dpi(None),
            0,
            "finer dots never need a bigger code"
        );
        ed.set_dpi_choice(reyin_model::media::DpiChoice::Fixed(Dpi::square(150)));
        let n = ed.refit_for_dpi(None);
        assert_eq!(n, 1, "coarser dots need a bigger code");
        // Text bigger than the renderer allows at 600 dpi is brought down.
        let mut ed = Editor::new(label_doc(
            100_000,
            150_000,
            serde_json::json!({"type": "text", "id": "t", "text": "x", "sizePt": 400.0,
                "frame": {"x": 0, "y": 0, "w": 90000, "h": 90000}}),
        ));
        ed.set_dpi_choice(reyin_model::media::DpiChoice::Fixed(Dpi::square(600)));
        assert_eq!(ed.refit_for_dpi(None), 1);
        let Element::Text(t) = &ed.document().elements[0] else {
            panic!("text")
        };
        assert!(t.size_pt <= crate::max_text_size_pt(600));
    }

    #[test]
    fn a_non_qr_element_is_refused() {
        let mut ed = Editor::new(label_doc(
            50_000,
            30_000,
            serde_json::json!({"type": "text", "id": "t", "text": "x",
                "frame": {"x": 0, "y": 0, "w": 10000, "h": 5000}}),
        ));
        assert!(matches!(
            ed.update_qr(0, None, None, None),
            Err(QrFitError::NotQr)
        ));
    }
}
