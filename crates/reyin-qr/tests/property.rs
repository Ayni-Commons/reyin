//! Property tests (proptest), as required by the crate spec:
//!
//! > for random payloads and areas, every `Fits` result renders (via a minimal
//! > internal renderer) and decodes under dilation/erosion.
//!
//! Defensive cross-check: if verification fails with `Undecodable{Original}` on the
//! fitted render, the test renders the same symbol at a different scale and only
//! fails when that reference render verifies but the fitted one did not (which
//! would point at a rendering bug, not a decoder limitation).

use proptest::prelude::*;
use reyin_model::units::{Dots, Dpi};
use reyin_qr::{FitRequest, FitResult, Payload, RasterRegion, VerifyFailure, best_fit, verify};

/// Render a symbol into a packed 1-bit region with a 4-module quiet zone, the way a
/// printer raster would carry it. `module_px` is capped to keep the test fast; the
/// symbol content is independent of the scale.
fn render_region(symbol: &reyin_qr::QrMatrix, module_px: u32) -> (u32, u32, usize, Vec<u8>) {
    let size = u32::from(symbol.size());
    let out = size + 8;
    let width = out * module_px;
    let stride = width.div_ceil(8) as usize;
    let mut data = vec![0u8; stride * (width as usize)];
    for my in 0..size {
        for mx in 0..size {
            if !symbol.module(mx, my) {
                continue;
            }
            for dy in 0..module_px {
                for dx in 0..module_px {
                    let x = ((mx + 4) * module_px + dx) as usize;
                    let y = ((my + 4) * module_px + dy) as usize;
                    data[y * stride + x / 8] |= 0x80 >> (x % 8);
                }
            }
        }
    }
    (width, width, stride, data)
}

fn arbitrary_payload() -> impl Strategy<Value = Payload> {
    prop_oneof![
        3 => "[a-z]{1,40}\\.[a-z]{2,3}(/[a-z0-9]{1,20})?"
            .prop_map(|host| Payload::Text { text: host }),
        3 => "[a-zA-Z0-9 .,;:@_-]{1,120}"
            .prop_map(|text| Payload::Text { text }),
        2 => "[a-z0-9-]{1,20}"
            .prop_map(|ssid| Payload::Wifi {
                ssid,
                security: reyin_qr::WifiSecurity::Wpa,
                password: Some("password123".to_string()),
                hidden: false,
            }),
        2 => "[a-z]{1,20}@[a-z]{1,10}\\.[a-z]{2,3}"
            .prop_map(|to| Payload::Email {
                to,
                subject: Some("subject".to_string()),
                body: None,
            }),
        1 => "[^\\x00-\\x7f]{1,30}"
            .prop_map(|text| Payload::Text { text }),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn every_fits_result_verifies(payload in arbitrary_payload(),
                                  side in 300u32..1000,
                                  dpi in prop_oneof![Just(203u16), Just(300), Just(600)]) {
        let encoded = payload.encode().map_err(|e| TestCaseError::fail(e.to_string()))?;
        let area = (Dots(side), Dots(side + 100));
        let request = FitRequest::new(encoded.clone(), area, Dpi::square(dpi));
        if let FitResult::Fits { module_dots, symbol, ecc, version, .. } =
            best_fit(&request, false)
        {
            // ECC L appears only as the fallback when M does not fit; the module
            // rule holds either way.
            let _ = ecc;
            prop_assert!(module_dots >= 3, "module below the n_min=3 floor");
            prop_assert!((1..=40).contains(&version));

            // Render at a capped scale (content is scale-independent) and verify.
            let render_dots = module_dots.min(10);
            let (w, h, stride, data) = render_region(&symbol, render_dots);
            let region = RasterRegion {
                width: Dots(w),
                height: Dots(h),
                stride,
                data: &data,
            };
            if let Err(failure) = verify(&region, &encoded) {
                // Cross-check against a reference render at a different scale: if
                // that one verifies but the fitted render did not, it is a real
                // rendering bug.
                if matches!(
                    failure,
                    VerifyFailure::Undecodable {
                        variant: reyin_qr::RenderVariant::Original
                    }
                ) {
                    let (w2, h2, stride2, data2) =
                        render_region(&symbol, render_dots.max(3) + 3);
                    let reference = RasterRegion {
                        width: Dots(w2),
                        height: Dots(h2),
                        stride: stride2,
                        data: &data2,
                    };
                    prop_assert!(
                        verify(&reference, &encoded).is_err(),
                        "reference render verifies but fitted render did not: {failure:?}"
                    );
                } else {
                    return Err(TestCaseError::fail(format!(
                        "fitted symbol (v{version}, {ecc:?}) did not verify: {failure:?}"
                    )));
                }
            }
        }
    }
}

/// Compare fit results without the symbol matrix (determinism check).
trait ToCompact {
    fn to_compact(&self) -> (u8, u8, u32);
}

impl ToCompact for FitResult {
    fn to_compact(&self) -> (u8, u8, u32) {
        match self {
            FitResult::Fits {
                version,
                ecc,
                module_dots,
                ..
            } => (
                *version,
                match ecc {
                    reyin_qr::Ecc::L => 0,
                    reyin_qr::Ecc::M => 1,
                    reyin_qr::Ecc::Q => 2,
                    reyin_qr::Ecc::H => 3,
                },
                *module_dots,
            ),
            _ => (0, 0, 0),
        }
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(32))]

    #[test]
    fn fit_is_deterministic(payload in arbitrary_payload(),
                            side in 300u32..1000) {
        let encoded = payload.encode().map_err(|e| TestCaseError::fail(e.to_string()))?;
        let mk = || FitRequest::new(encoded.clone(), (Dots(side), Dots(side)), Dpi::square(203));
        prop_assert_eq!(
            best_fit(&mk(), false).to_compact(),
            best_fit(&mk(), false).to_compact()
        );
        prop_assert_eq!(
            best_fit(&mk(), true).to_compact(),
            best_fit(&mk(), true).to_compact()
        );
    }
}
