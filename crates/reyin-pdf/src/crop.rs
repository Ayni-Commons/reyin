//! Auto label crop: detect a label-sized content region on a host page.
//!
//! Algorithm (per the crate spec): for Letter/A4 host pages, render a
//! low-resolution (36 dpi) grey preview, take the bounding box of non-white
//! content, and if it is within 5 % of the target media size (either
//! orientation), crop to it.

use reyin_model::media::MediaSize;
#[cfg(test)]
use reyin_model::units::Um;

/// Preview resolution for content detection, in dpi (spec: 36 dpi).
pub(crate) const PREVIEW_DPI: u32 = 36;

/// Grey value at or above which a preview pixel counts as white.
pub(crate) const WHITE_THRESHOLD: u8 = 245;

/// Letter width (215.9 mm) and height (279.4 mm), micrometres.
const LETTER: (i64, i64) = (215_900, 279_400);

/// A4 width (210 mm) and height (297 mm), micrometres.
const A4: (i64, i64) = (210_000, 297_000);

/// A rectangle in points, top-left origin (PDF device space), after rotation.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct CropRect {
    /// Left edge.
    pub x0: f32,
    /// Top edge.
    pub y0: f32,
    /// Right edge (exclusive).
    pub x1: f32,
    /// Bottom edge (exclusive).
    pub y1: f32,
}

impl CropRect {
    /// Width in points.
    pub fn width(&self) -> f32 {
        self.x1 - self.x0
    }

    /// Height in points.
    pub fn height(&self) -> f32 {
        self.y1 - self.y0
    }
}

/// Whether the page (in micrometres, after rotation) is a Letter or A4 host
/// page within `tolerance_um` per side.
pub(crate) fn is_host_page(w_um: i64, h_um: i64, tolerance_um: i64) -> bool {
    [(LETTER.0, LETTER.1), (A4.0, A4.1)]
        .into_iter()
        .any(|(pw, ph)| (w_um - pw).abs() <= tolerance_um && (h_um - ph).abs() <= tolerance_um)
        || [(LETTER.1, LETTER.0), (A4.1, A4.0)]
            .into_iter()
            .any(|(pw, ph)| (w_um - pw).abs() <= tolerance_um && (h_um - ph).abs() <= tolerance_um)
}

/// Bounding box of non-white pixels in a grey buffer.
///
/// Returns `(left, top, right, bottom)` pixel coordinates, `right`/`bottom`
/// exclusive, or `None` when the page is entirely white. `stride` is the
/// number of bytes per row (≥ `width`).
pub(crate) fn content_bbox(
    gray: &[u8],
    width: u32,
    height: u32,
    stride: usize,
) -> Option<(u32, u32, u32, u32)> {
    let width = width as usize;
    let height = height as usize;
    if width == 0 || height == 0 || stride < width || gray.len() < stride * height {
        return None;
    }
    let mut left = width;
    let mut top = height;
    let mut right = 0usize;
    let mut bottom = 0usize;
    let mut any = false;
    for y in 0..height {
        let row = &gray[y * stride..y * stride + width];
        for (x, &px) in row.iter().enumerate() {
            if px < WHITE_THRESHOLD {
                any = true;
                left = left.min(x);
                right = right.max(x + 1);
                top = top.min(y);
                bottom = bottom.max(y + 1);
            }
        }
    }
    any.then_some((left as u32, top as u32, right as u32, bottom as u32))
}

/// Decide the crop rectangle for a host page.
///
/// `bbox_px` is the content bounding box in `preview` pixels covering a page
/// of `page_w_pt` × `page_h_pt`; `preview` is the pixel width/height of that
/// preview. `media` is the target stock. When the content matches the media
/// within `tolerance` (spec: 5 %), in either orientation, the page is cropped
/// to the *label size* — a rectangle of the media's dimensions centred on the
/// content (clamped to the page) — not to the content itself, so a matching
/// label prints truly 1:1. Continuous stock (`length: None`) supplies the
/// width; the length comes from the content. Returns the crop rectangle in
/// points, top-left origin.
pub(crate) fn detect_label_crop(
    page_w_pt: f32,
    page_h_pt: f32,
    preview: (u32, u32),
    bbox_px: (u32, u32, u32, u32),
    media: MediaSize,
    tolerance: f64,
) -> Option<CropRect> {
    let w_um = pt_to_um(page_w_pt);
    let h_um = pt_to_um(page_h_pt);
    if !is_host_page(w_um, h_um, 2_000) {
        return None;
    }

    // Content size in micrometres, derived from the preview pixel bbox.
    let scale_x = page_w_pt / f32::max(preview.0 as f32, 1.0);
    let scale_y = page_h_pt / f32::max(preview.1 as f32, 1.0);
    let content_w_um = pt_to_um((bbox_px.2 - bbox_px.0) as f32 * scale_x);
    let content_h_um = pt_to_um((bbox_px.3 - bbox_px.1) as f32 * scale_y);

    let media_w = i64::from(media.width.0);
    let close = |a: i64, b: i64| a >= 0 && (a - b).unsigned_abs() <= (b as f64 * tolerance) as u64;
    let media_l = media.length.map(|l| i64::from(l.0));
    let direct = media_l.is_some_and(|ml| close(content_w_um, media_w) && close(content_h_um, ml));
    let swapped = media_l.is_some_and(|ml| close(content_h_um, media_w) && close(content_w_um, ml));
    let continuous = media_l.is_none() && close(content_w_um, media_w);
    if !direct && !swapped && !continuous {
        return None;
    }

    // Crop dimensions in micrometres: the label size (both axes swapped when
    // the content matches rotated); continuous stock takes the label width
    // and the content length.
    let (crop_w_um, crop_h_um) = match (direct, swapped) {
        (true, _) => (media_w, media_l.unwrap_or(0)),
        (_, true) => (media_l.unwrap_or(0), media_w),
        _ => (media_w, content_h_um),
    };
    let crop_w_pt = um_to_pt(crop_w_um);
    let crop_h_pt = um_to_pt(crop_h_um);
    if crop_w_pt >= page_w_pt || crop_h_pt >= page_h_pt {
        return None;
    }

    // Centre the label rectangle on the content bounding box.
    let cx = (bbox_px.0 + bbox_px.2) as f32 * scale_x * 0.5;
    let cy = (bbox_px.1 + bbox_px.3) as f32 * scale_y * 0.5;
    let x0 = (cx - crop_w_pt * 0.5).clamp(0.0, page_w_pt - crop_w_pt);
    let y0 = (cy - crop_h_pt * 0.5).clamp(0.0, page_h_pt - crop_h_pt);
    Some(CropRect {
        x0,
        y0,
        x1: x0 + crop_w_pt,
        y1: y0 + crop_h_pt,
    })
}

/// Points to micrometres (`pt × 25 400 / 72`).
fn pt_to_um(pt: f32) -> i64 {
    (f64::from(pt) * 25_400.0 / 72.0) as i64
}

/// Micrometres to points.
fn um_to_pt(um: i64) -> f32 {
    (um as f64 * 72.0 / 25_400.0) as f32
}

/// Size tolerance for "page matches media" (spec: within 1 mm).
pub(crate) const MATCH_TOLERANCE_UM: i64 = 1_000;

/// Whether `(w_um, h_um)` matches the media size within [`MATCH_TOLERANCE_UM`],
/// in either orientation. Continuous media (`length: None`) only matches on
/// width; the page is expected to supply the length.
pub(crate) fn matches_media(w_um: i64, h_um: i64, media: MediaSize) -> MediaMatch {
    let mw = i64::from(media.width.0);
    if (w_um - mw).abs() <= MATCH_TOLERANCE_UM {
        match media.length {
            Some(ml) if (h_um - i64::from(ml.0)).abs() <= MATCH_TOLERANCE_UM => {
                return MediaMatch::Direct;
            }
            None => return MediaMatch::Direct,
            Some(_) => {}
        }
    }
    if let Some(ml) = media.length {
        let ml = i64::from(ml.0);
        if (h_um - mw).abs() <= MATCH_TOLERANCE_UM && (w_um - ml).abs() <= MATCH_TOLERANCE_UM {
            return MediaMatch::Rotated;
        }
    }
    MediaMatch::No
}

/// Result of comparing a page size against the media size.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum MediaMatch {
    /// Same orientation as the media.
    Direct,
    /// 90° rotated relative to the media.
    Rotated,
    /// No match.
    No,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn media(w_mm: i32, l_mm: Option<i32>) -> MediaSize {
        MediaSize {
            width: Um::from_mm(w_mm),
            length: l_mm.map(Um::from_mm),
        }
    }

    #[test]
    fn bbox_finds_content() {
        // 4×4, one black pixel at (1, 2).
        let mut g = vec![255u8; 16];
        g[2 * 4 + 1] = 0;
        assert_eq!(content_bbox(&g, 4, 4, 4), Some((1, 2, 2, 3)));
        assert_eq!(content_bbox(&[255u8; 16], 4, 4, 4), None);
        assert_eq!(content_bbox(&g, 4, 4, 8), None); // buffer too small
        assert_eq!(content_bbox(&g, 0, 4, 4), None);
    }

    #[test]
    fn detects_letter_and_a4() {
        assert!(is_host_page(215_900, 279_400, 2_000));
        assert!(is_host_page(279_400, 215_900, 2_000)); // rotated Letter
        assert!(is_host_page(210_000, 297_000, 2_000));
        assert!(!is_host_page(152_400, 101_600, 2_000)); // 6×4 in label
        assert!(!is_host_page(219_000, 279_400, 2_000)); // 3.1 mm off
    }

    #[test]
    fn crop_matches_label_on_letter() {
        // Letter page 612×792 pt; preview 306×396 px at 36 dpi; content is a
        // 4×6 in (288×432 pt) carrier label centred with 1 pt of margin.
        let page = (612.0, 792.0);
        let preview = (306u32, 396u32);
        // Content bbox in preview px: 4×6 in = 144×216 px at 36 dpi, centred.
        let x0 = (612.0 - 288.0) / 2.0 / 2.0; // pt → px at 36 dpi is pt/2
        let y0 = (396 - 216) / 2;
        let bbox = (x0 as u32, y0, x0 as u32 + 144, y0 + 216);
        let rect = detect_label_crop(page.0, page.1, preview, bbox, media(102, Some(152)), 0.05);
        let rect = rect.expect("4×6 content on Letter with 4×6 media must crop");
        assert!((rect.width() - 288.0).abs() < 4.0, "{}", rect.width());
        assert!((rect.height() - 432.0).abs() < 4.0, "{}", rect.height());
    }

    #[test]
    fn crop_rejects_non_host_page() {
        // A 4×6 page with 4×6 media is a direct match, not a crop case.
        let bbox = (0, 0, 72, 108); // whole page
        assert_eq!(
            detect_label_crop(288.0, 432.0, (72, 108), bbox, media(102, Some(152)), 0.05),
            None
        );
    }

    #[test]
    fn crop_rejects_oversized_content() {
        // Content 50 % wider than the media: no crop.
        let bbox = (0, 0, 216, 216);
        assert_eq!(
            detect_label_crop(612.0, 792.0, (306, 396), bbox, media(102, Some(152)), 0.05),
            None
        );
    }

    #[test]
    fn crop_allows_continuous_stock() {
        // Continuous 102 mm stock: any content length is fine when the width
        // matches.
        let bbox = (76, 180, 76 + 144, 180 + 144);
        let rect = detect_label_crop(612.0, 792.0, (306, 396), bbox, media(102, None), 0.05);
        assert!(rect.is_some());
    }

    #[test]
    fn media_match_directions() {
        let m = media(102, Some(152));
        assert_eq!(matches_media(101_900, 152_400, m), MediaMatch::Direct);
        assert_eq!(matches_media(152_400, 101_900, m), MediaMatch::Rotated);
        assert_eq!(matches_media(100_000, 150_000, m), MediaMatch::No);
        // Within 1 mm still matches.
        assert_eq!(matches_media(102_500, 152_900, m), MediaMatch::Direct);
        // Continuous: width only.
        assert_eq!(
            matches_media(102_000, 999_000, media(102, None)),
            MediaMatch::Direct
        );
    }
}
