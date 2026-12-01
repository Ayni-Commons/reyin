//! QR elements: fit and render through `reyin-qr` (the only path that produces
//! symbols). The error correction asked for is used when the payload fits at it;
//! otherwise the fit falls back to a weaker level (down to L) and the caller warns.

use reyin_model::label::{Ecc, QrElement};
use reyin_model::units::{Dots, Dpi, Um};
use reyin_qr::{FitRequest, FitResult};

use crate::bitmap::Bitmap;
use crate::error::RenderError;

/// A fitted QR symbol ready for drawing: module matrix, whole-dot module pitch and
/// the symbol side in dots (including the 4-module quiet zone).
pub(crate) struct FittedQr {
    pub(crate) modules: Bitmap,
    pub(crate) module_dots: u32,
    /// Symbol side in dots (modules only; the 4-module quiet zone is added by
    /// the verification region and lies inside the frame).
    pub(crate) side_dots: u32,
    pub(crate) version: u8,
    /// The error correction level of the symbol.
    pub(crate) ecc: reyin_qr::Ecc,
    /// The level the element asked for; `ecc` is below it after a fallback.
    pub(crate) requested: reyin_qr::Ecc,
    /// The encoded payload, kept so the drawn symbol can be verified.
    pub(crate) data: Vec<u8>,
    /// Whether the payload needs ECI 26 when verified.
    pub(crate) eci_utf8: bool,
}

/// Fit the element's structured payload into `frame` (dots, quiet zone included).
///
/// `logo_side_modules` is the centered square (in modules) the caller reserved for a
/// logo; pass 0 for none. It is validated against the ECC level by `reyin-qr`'s fit.
pub(crate) fn fit_qr(
    el: &QrElement,
    frame: (u32, u32),
    dpi: Dpi,
    logo_side_modules: u32,
) -> Result<FittedQr, RenderError> {
    let payload: reyin_qr::Payload = serde_json::from_value(el.payload.clone())
        .map_err(|e| RenderError::InvalidDocument(format!("{}: QR payload: {e}", el.common.id)))?;
    let issues = payload.validate();
    if let Some(issue) = issues
        .iter()
        .find(|i| matches!(i.severity, reyin_qr::Severity::Error))
    {
        return Err(RenderError::InvalidDocument(format!(
            "{}: QR payload field {}: {}",
            el.common.id, issue.field, issue.message
        )));
    }
    // Build the encoded payload directly: `Payload::encode` re-derives the
    // capacity table with a binary search over full QR encodes on every call
    // (tens of milliseconds), which would dominate layout time. The capacity
    // check only improves the error for oversized payloads; `reyin_qr::fit`
    // reports `TooLarge` with suggestions instead, so nothing is lost.
    let data = payload.serialize_bytes();
    let encoded = reyin_qr::EncodedPayload {
        eci_utf8: !data.is_ascii(),
        data,
    };
    let expected_data = encoded.data.clone();
    let expected_eci = encoded.eci_utf8;
    let mut request = FitRequest::new(encoded, (Dots(frame.0), Dots(frame.1)), dpi);
    let requested = match el.ecc {
        Ecc::L => reyin_qr::Ecc::L,
        Ecc::M => reyin_qr::Ecc::M,
        Ecc::Q => reyin_qr::Ecc::Q,
        Ecc::H => reyin_qr::Ecc::H,
    };
    request.ecc_min = match el.ecc {
        Ecc::L => reyin_qr::Ecc::L,
        Ecc::M => reyin_qr::Ecc::M,
        Ecc::Q => reyin_qr::Ecc::Q,
        Ecc::H => reyin_qr::Ecc::H,
    };
    // The model rejects a smaller value; clamp defensively so a direct fit call
    // cannot draw a module below the scanning floor.
    request.min_module = Um(el.min_module_um.0.max(reyin_model::label::QR_MIN_MODULE_UM));
    request.version = el.version;
    if let Some(version) = el.version
        && !(1..=40).contains(&version)
    {
        return Err(RenderError::InvalidDocument(format!(
            "{}: QR version must be 1..=40, got {version}",
            el.common.id
        )));
    }
    request.structured = Some(payload);

    match reyin_qr::fit(&request) {
        FitResult::Fits {
            version,
            module_dots,
            ecc,
            symbol,
            ..
        } => {
            if logo_side_modules > 0 {
                // Validate the exact centered overlay that layout will draw,
                // in synthetic micrometres so no dot-to-um rounding changes it.
                let side = (u32::from(version) * 4 + 17) / 5;
                reyin_qr::check_logo(
                    &symbol,
                    ecc,
                    &reyin_qr::LogoSpec::square(Um(side as i32 * 1000)),
                    Um(1000),
                )
                .map_err(|e| RenderError::QrDoesNotFit(format!("{}: logo: {e}", el.common.id)))?;
            }
            let size = symbol.size();
            let mut modules = Bitmap::blank(u32::from(size), u32::from(size));
            for y in 0..u32::from(size) {
                for x in 0..u32::from(size) {
                    if symbol.module(x, y) {
                        modules.set_dot(x, y);
                    }
                }
            }
            let side_dots = u32::from(size).checked_mul(module_dots).ok_or_else(|| {
                RenderError::TooLarge(format!("{}: QR symbol too large", el.common.id))
            })?;
            Ok(FittedQr {
                modules,
                module_dots,
                side_dots,
                version,
                ecc,
                requested,
                data: expected_data,
                eci_utf8: expected_eci,
            })
        }
        FitResult::FitsOnlyAtL { .. } => Err(RenderError::QrDoesNotFit(format!(
            "{}: payload fits only at a lower error correction",
            el.common.id
        ))),
        FitResult::TooLarge { .. } => Err(RenderError::QrDoesNotFit(format!(
            "{}: payload does not fit the frame at {} dpi with modules of at least {} mm \
             (phones cannot read smaller ones); enlarge the frame, shorten the payload, \
             lower the error correction or use a higher-resolution printer",
            el.common.id,
            dpi.y.max(dpi.x),
            f64::from(request.min_module.0) / 1000.0
        ))),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn fit_clamps_a_sub_floor_min_module() {
        // At 600 dpi the 400 µm floor needs 10 dots per module: a 100-dot frame
        // only fits a sub-floor 4-dot module, so the defensive clamp must refuse.
        let el: QrElement = serde_json::from_value(serde_json::json!({
            "id": "q",
            "frame": {"x": 0, "y": 0, "w": 5000, "h": 5000},
            "payload": {"format": "text", "text": "hi"},
            "ecc": "M",
            "minModuleUm": 100
        }))
        .unwrap();
        let err = match fit_qr(&el, (100, 100), Dpi::square(600), 0) {
            Ok(_) => panic!("a sub-floor module must not fit"),
            Err(err) => err,
        };
        assert!(matches!(err, RenderError::QrDoesNotFit(_)), "{err}");
    }
}
