//! Verification: decode a rendered 1-bit region and stress it with ±1 dot of
//! simulated print growth (thermal printing spreads dots — see
//! `docs/standards/qr-code.md` "Print growth").
//!
//! The region must decode as is. For the growth simulation, Reyin applies ±1 dot of
//! dot gain and then inverts it (dilation followed by erosion, and vice versa):
//! the recovered symbol must still decode to the same payload. Decoding the morphed
//! image *directly* is not viable at small module sizes — at 3 dots per module a
//! 1-dot dilation turns the finder's 1:1:3:1:1 run lengths into roughly 5:1:13:1:5,
//! which no ratio-based detector (ZXing-derived ones included) accepts. At the
//! enforced minimum of 3 dots per module, a 1-dot closing/opening is also the
//! identity on a clean ideal grid, so this stress does **not** detect real printer
//! dot gain: it only rejects grids whose structure is already broken. The production
//! renderer verifies the drawn raster as printed, which is the check that covers
//! logos, rotation and neighbouring ink.

use crate::EncodedPayload;
use crate::matrix::RasterRegion;

/// Which rendering of the region failed to decode.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum RenderVariant {
    /// The region exactly as rendered.
    Original,
    /// Black dots grown by one dot (simulates ink spread), then recovered.
    Dilated,
    /// Black dots shrunk by one dot (simulates weak print), then recovered.
    Eroded,
}

impl RenderVariant {
    /// Stable name for logs.
    pub const fn name(self) -> &'static str {
        match self {
            RenderVariant::Original => "original",
            RenderVariant::Dilated => "dilated",
            RenderVariant::Eroded => "eroded",
        }
    }
}

/// Why verification failed.
#[derive(Clone, Debug, PartialEq)]
pub enum VerifyFailure {
    /// The region did not decode as a QR symbol (in one of the three variants).
    Undecodable {
        /// The first variant that failed.
        variant: RenderVariant,
    },
    /// The region decoded, but the content differs from the expected payload.
    ContentMismatch {
        /// Which variant mismatched.
        variant: RenderVariant,
        /// What the decoder returned (lossy for non-UTF-8 bytes), truncated to 64
        /// chars so logs never carry full payloads.
        decoded: String,
    },
}

impl VerifyFailure {
    /// The stable error code used when converting into `reyin-model` errors.
    pub fn error_code(&self) -> reyin_model::ErrorCode {
        reyin_model::ErrorCode::EQrVerifyFailed
    }
}

/// Decode the rendered 1-bit region and check it against the expected payload.
///
/// The region must include the quiet zone, exactly as printed. The original must
/// decode; the dilated and eroded variants (each recovered by the inverse operation)
/// must decode to the same content.
pub fn verify(region: &RasterRegion, expected: &EncodedPayload) -> Result<(), VerifyFailure> {
    region.validate().map_err(|_| VerifyFailure::Undecodable {
        variant: RenderVariant::Original,
    })?;
    let w = usize::try_from(region.width.0).unwrap_or(0);
    let h = usize::try_from(region.height.0).unwrap_or(0);
    let bits = to_bits(region, w, h);

    // 1. The original region must decode and match.
    let decoded = decode_bits(&bits, w, h).ok_or(VerifyFailure::Undecodable {
        variant: RenderVariant::Original,
    })?;
    if !content_matches(&decoded, expected) {
        return Err(VerifyFailure::ContentMismatch {
            variant: RenderVariant::Original,
            decoded: truncate(&decoded),
        });
    }

    // 2. Print-growth simulation: ±1 dot of dot gain, inverted, must still decode.
    for (variant, grown, recover) in [
        (RenderVariant::Dilated, Morph::Dilate, Morph::Erode),
        (RenderVariant::Eroded, Morph::Erode, Morph::Dilate),
    ] {
        let stressed = morph(&morph(&bits, w, h, grown), w, h, recover);
        let decoded = decode_bits(&stressed, w, h).ok_or(VerifyFailure::Undecodable { variant })?;
        if !content_matches(&decoded, expected) {
            return Err(VerifyFailure::ContentMismatch {
                variant,
                decoded: truncate(&decoded),
            });
        }
    }
    Ok(())
}

#[derive(Copy, Clone)]
enum Morph {
    Dilate,
    Erode,
}

/// Convert the 1-bit region to a boolean grid (`true` = black).
fn to_bits(region: &RasterRegion, w: usize, h: usize) -> Vec<bool> {
    let mut bits = vec![false; w.saturating_mul(h)];
    for y in 0..h {
        for x in 0..w {
            if region.dot(x as u32, y as u32) {
                bits[y * w + x] = true;
            }
        }
    }
    bits
}

/// 3x3 binary morphology on the dot grid.
fn morph(bits: &[bool], w: usize, h: usize, op: Morph) -> Vec<bool> {
    let dot = |x: isize, y: isize| -> bool {
        if x < 0 || y < 0 || x >= w as isize || y >= h as isize {
            return false;
        }
        bits[y as usize * w + x as usize]
    };
    let mut out = vec![false; w * h];
    for y in 0..h as isize {
        for x in 0..w as isize {
            let mut all = true;
            let mut any = false;
            for dy in -1..=1 {
                for dx in -1..=1 {
                    let d = dot(x + dx, y + dy);
                    any |= d;
                    all &= d;
                }
            }
            out[y as usize * w + x as usize] = match op {
                Morph::Dilate => any,
                Morph::Erode => all,
            };
        }
    }
    out
}

fn truncate(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).chars().take(64).collect()
}

/// Byte-exact content comparison: `quircs` returns the payload bytes of the
/// segments (numeric and alphanumeric payloads come back as their ASCII text,
/// byte payloads verbatim), which is exactly what `EncodedPayload.data` holds.
fn content_matches(decoded: &[u8], expected: &EncodedPayload) -> bool {
    decoded == expected.data.as_slice()
}

/// Decode a boolean dot grid with the QR decoder (`quircs`: detection, perspective
/// correction, Reed-Solomon error correction). Returns the payload bytes.
fn decode_bits(bits: &[bool], w: usize, h: usize) -> Option<Vec<u8>> {
    if w < 21 || h < 21 || w.checked_mul(h)? != bits.len() {
        return None;
    }
    // Rebuild a grayscale buffer (0 = black, 255 = white) for the decoder.
    let luma: Vec<u8> = bits.iter().map(|&b| if b { 0 } else { 255 }).collect();
    let mut decoder = quircs::Quirc::default();
    let mut codes = decoder.identify(w, h, &luma);
    let code = codes.next()?.ok()?;
    let data = code.decode().ok()?;
    Some(data.payload)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::FitRequest;
    use crate::FitResult;
    use crate::best_fit;
    use crate::matrix::rasterize_luma;
    use crate::payload::Payload;
    use reyin_model::units::{Dots, Dpi};

    /// Render a payload at the given module size with a 4-module quiet zone, packed
    /// into a 1-bit region (like a real printer raster).
    fn render_region(payload: &Payload, module_px: u32) -> (u32, u32, Vec<u8>) {
        let encoded = payload.encode().unwrap();
        let area = (Dots(2000), Dots(2000));
        let FitResult::Fits { symbol, .. } =
            best_fit(&FitRequest::new(encoded, area, Dpi::square(203)), false)
        else {
            panic!("must fit");
        };
        rasterize_luma(&symbol, module_px, 4)
    }

    fn verify_rendered(payload: &Payload, module_px: u32) -> Result<(), VerifyFailure> {
        let (w, h, luma) = render_region(payload, module_px);
        let stride = w.div_ceil(8) as usize;
        let mut data = vec![0u8; stride * h as usize];
        for y in 0..h as usize {
            for x in 0..w as usize {
                if luma[y * w as usize + x] == 0 {
                    data[y * stride + x / 8] |= 0x80 >> (x % 8);
                }
            }
        }
        let region = RasterRegion {
            width: Dots(w),
            height: Dots(h),
            stride,
            data: &data,
        };
        verify(&region, &payload.encode().unwrap())
    }

    #[test]
    fn rendered_symbol_verifies() {
        let payload = Payload::Url {
            url: "https://example.com/verify".into(),
        };
        verify_rendered(&payload, 3).expect("n=3 render must verify");
        verify_rendered(&payload, 4).expect("n=4 render must verify");
    }

    #[test]
    fn rendered_unicode_verifies() {
        let payload = Payload::Text {
            text: "Acentuação e emoji 😀 para testar".into(),
        };
        verify_rendered(&payload, 3).expect("UTF-8 payload with ECI must verify");
    }

    #[test]
    fn blank_region_fails() {
        let payload = Payload::Url {
            url: "https://example.com".into(),
        };
        let data = vec![0u8; 100 * 10];
        let region = RasterRegion {
            width: Dots(100),
            height: Dots(80),
            stride: 10,
            data: &data,
        };
        let err = verify(&region, &payload.encode().unwrap()).unwrap_err();
        assert_eq!(
            err,
            VerifyFailure::Undecodable {
                variant: RenderVariant::Original
            }
        );
    }

    #[test]
    fn wrong_payload_mismatch() {
        let payload = Payload::Url {
            url: "https://example.com/one".into(),
        };
        let other = Payload::Url {
            url: "https://example.com/two-very-different-path".into(),
        };
        let (w, h, luma) = render_region(&payload, 4);
        let stride = w.div_ceil(8) as usize;
        let mut data = vec![0u8; stride * h as usize];
        for y in 0..h as usize {
            for x in 0..w as usize {
                if luma[y * w as usize + x] == 0 {
                    data[y * stride + x / 8] |= 0x80 >> (x % 8);
                }
            }
        }
        let region = RasterRegion {
            width: Dots(w),
            height: Dots(h),
            stride,
            data: &data,
        };
        let err = verify(&region, &other.encode().unwrap()).unwrap_err();
        assert!(matches!(
            err,
            VerifyFailure::ContentMismatch {
                variant: RenderVariant::Original,
                ..
            }
        ));
    }

    #[test]
    fn severe_growth_is_rejected() {
        // A symbol whose quiet zone is destroyed by growth must not verify: apply
        // repeated dilation so the recovery cannot restore the structure.
        let payload = Payload::Url {
            url: "https://example.com/g".into(),
        };
        let (w, h, luma) = render_region(&payload, 3);
        let stride = w.div_ceil(8) as usize;
        let mut bits = vec![false; (w * h) as usize];
        for y in 0..h as usize {
            for x in 0..w as usize {
                bits[y * w as usize + x] = luma[y * w as usize + x] == 0;
            }
        }
        // Dilate 3 times (way beyond 1 dot of gain): recovery by erosion cannot
        // restore the finders.
        let mut grown = bits.clone();
        for _ in 0..3 {
            grown = morph(&grown, w as usize, h as usize, Morph::Dilate);
        }
        let mut data = vec![0u8; stride * h as usize];
        for y in 0..h as usize {
            for x in 0..w as usize {
                if grown[y * w as usize + x] {
                    data[y * stride + x / 8] |= 0x80 >> (x % 8);
                }
            }
        }
        let region = RasterRegion {
            width: Dots(w),
            height: Dots(h),
            stride,
            data: &data,
        };
        let err = verify(&region, &payload.encode().unwrap()).unwrap_err();
        assert!(matches!(err, VerifyFailure::Undecodable { .. }));
    }

    #[test]
    fn variant_names_are_stable() {
        assert_eq!(RenderVariant::Original.name(), "original");
        assert_eq!(RenderVariant::Dilated.name(), "dilated");
        assert_eq!(RenderVariant::Eroded.name(), "eroded");
    }
}
