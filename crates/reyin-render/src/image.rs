//! Image elements: decode raster assets and SVG, scale to the frame, dither to 1-bit.

use reyin_formats::{GrayBandInfo, GraySource, Limits};
use reyin_model::label::{ImageElement, ImageFit};
use reyin_model::raster::GrayBand;

use crate::bitmap::Bitmap;
use crate::error::RenderError;
use crate::scale::{self, Gray};

/// Decode limits for image assets: generous for label use, still bounded.
fn limits() -> Limits {
    Limits {
        max_width_px: 8192,
        max_height_px: 8192,
        max_pages: 1,
        max_bytes: 64 * 1024 * 1024,
    }
}

/// A decoded image ready for scaling.
enum Decoded {
    Gray(Gray),
    /// RGBA, row-major, 4 bytes per pixel.
    Rgba {
        width: u32,
        height: u32,
        data: Vec<u8>,
    },
}

/// Decode `bytes` (PNG, JPEG or SVG) into greyscale. Raster assets keep their
/// native resolution; an SVG is rasterized at `target_px` (the element frame in
/// dots) when that is larger than its intrinsic size, so vector art is drawn at
/// device resolution instead of being upscaled from its 96-dpi preview.
pub(crate) fn decode(
    el: &ImageElement,
    bytes: &[u8],
    target_px: Option<(u32, u32)>,
) -> Result<Gray, RenderError> {
    match decode_inner(el, bytes, target_px)? {
        Decoded::Gray(g) => Ok(g),
        Decoded::Rgba {
            width,
            height,
            data,
        } => {
            // Rec. 601 luma, then threshold below the mid-point (SVG is line art;
            // the spec says "rasterized, then thresholded").
            let level = el.threshold.unwrap_or(128);
            let mut gray = Vec::with_capacity(width as usize * height as usize);
            #[allow(clippy::chunks_exact_to_as_chunks)]
            for px in data.chunks_exact(4) {
                let r = u32::from(px[0]);
                let g = u32::from(px[1]);
                let b = u32::from(px[2]);
                let luma = (r * 299 + g * 587 + b * 114) / 1000;
                gray.push(if luma < u32::from(level) { 0 } else { 255 });
            }
            Gray::new(width, height, gray)
        }
    }
}

fn decode_inner(
    el: &ImageElement,
    bytes: &[u8],
    target_px: Option<(u32, u32)>,
) -> Result<Decoded, RenderError> {
    let id = &el.common.id;
    let err = |m: String| RenderError::Image(format!("{id}: {m}"));
    if looks_like_svg(bytes) {
        return decode_svg(el, bytes, target_px).map_err(|e| match e {
            RenderError::Svg(m) => RenderError::Image(format!("{id}: {m}")),
            other => other,
        });
    }
    let format =
        reyin_formats::sniff(bytes).ok_or_else(|| err("unrecognized image format".into()))?;
    let source: Box<dyn GraySource> = match format {
        reyin_formats::DocumentFormat::Png => {
            reyin_formats::png(std::io::Cursor::new(bytes.to_vec()), limits())
        }
        reyin_formats::DocumentFormat::Jpeg => {
            reyin_formats::jpeg(std::io::Cursor::new(bytes.to_vec()), limits())
        }
        other => return Err(err(format!("unsupported image format {other:?}"))),
    }
    .map_err(|e| err(format!("decode failed: {}", e.message)))?;
    decode_gray(source)
        .map(Decoded::Gray)
        .map_err(|e| err(e.to_string()))
}

/// SVG assets start with markup; sniff for `<svg` in the first bytes (after an
/// optional XML declaration or leading whitespace).
pub(crate) fn looks_like_svg(bytes: &[u8]) -> bool {
    let text: String = bytes
        .iter()
        .take(512)
        .map(|&b| if b.is_ascii() { b as char } else { ' ' })
        .collect();
    let trimmed = text.trim_start();
    trimmed.starts_with('<') && trimmed.contains("<svg")
}

/// Decode one greyscale page from a streaming source.
fn decode_gray(mut source: Box<dyn GraySource>) -> Result<Gray, RenderError> {
    let page = source
        .next_page()
        .map_err(|e| RenderError::Image(format!("decode failed: {}", e.message)))?
        .ok_or_else(|| RenderError::Image("image has no pages".into()))?;
    let w = page.width_px;
    let h = page.height_px;
    let mut data = Vec::with_capacity(w as usize * h as usize);
    let mut buf = Vec::new();
    loop {
        let band: Option<GrayBandInfo> = source
            .next_band(u32::MAX, &mut buf)
            .map_err(|e| RenderError::Image(format!("decode failed: {}", e.message)))?;
        let Some(info) = band else { break };
        let gray = GrayBand {
            y: info.y,
            rows: info.rows,
            width: info.width,
            stride: info.stride,
            data: &buf,
        };
        for row in 0..gray.rows {
            let start = row as usize * gray.stride;
            data.extend_from_slice(&gray.data[start..start + gray.width as usize]);
        }
    }
    Gray::new(w, h, data)
}

/// Render an SVG asset to RGBA at its device-raster size using the bundled fonts.
///
/// The raster is the cover scale of the intrinsic size to `target_px` (never
/// below intrinsic), bounded by 8192 dots per axis and 16 M pixels (64 MiB RGBA),
/// so vector content is drawn at the target device resolution instead of being
/// upscaled from a 96-dpi preview.
fn svg_render_size(
    intrinsic_w: u32,
    intrinsic_h: u32,
    target_px: Option<(u32, u32)>,
) -> (f64, u32, u32) {
    let iw = f64::from(intrinsic_w.max(1));
    let ih = f64::from(intrinsic_h.max(1));
    let cover = match target_px {
        Some((target_w, target_h)) => (f64::from(target_w) / iw)
            .max(f64::from(target_h) / ih)
            .max(1.0),
        None => 1.0,
    };
    const MAX_SVG_PIXELS: f64 = 16_777_216.0;
    let area_cap = (MAX_SVG_PIXELS / (iw * ih)).sqrt();
    let cap = (8192.0 / iw.max(ih)).min(area_cap);
    let scale = cover.min(cap).max(1.0);
    let w = (iw * scale).ceil().max(1.0) as u32;
    let h = (ih * scale).ceil().max(1.0) as u32;
    (scale, w, h)
}

/// Render an SVG asset to RGBA at its device-raster size using the bundled fonts.
fn decode_svg(
    el: &ImageElement,
    bytes: &[u8],
    target_px: Option<(u32, u32)>,
) -> Result<Decoded, RenderError> {
    let id = &el.common.id;
    // usvg 0.49 re-exports fontdb; the SVG's font database carries the bundled
    // fonts so SVG text renders hermetically.
    let mut fontdb = resvg::usvg::fontdb::Database::new();
    for (_, data) in crate::fonts::BUNDLED {
        use std::sync::Arc;
        fontdb.load_font_source(resvg::usvg::fontdb::Source::Binary(
            Arc::new((*data).to_vec()) as Arc<dyn AsRef<[u8]> + Sync + Send>,
        ));
    }
    // An SVG comes from a template or an upload, so it must not read files
    // from the machine that renders it: `<image href="/etc/...">` would
    // otherwise print any local PNG or JPEG. Only `data:` URLs resolve.
    let options = resvg::usvg::Options {
        fontdb: std::sync::Arc::new(fontdb),
        resources_dir: None,
        image_href_resolver: resvg::usvg::ImageHrefResolver {
            resolve_data: resvg::usvg::ImageHrefResolver::default_data_resolver(),
            resolve_string: Box::new(|_href, _opts| None),
        },
        ..Default::default()
    };
    let tree = resvg::usvg::Tree::from_data(bytes, &options)
        .map_err(|e| RenderError::Svg(format!("{id}: SVG parse failed: {e}")))?;
    // Rasterize at the target frame resolution (never below the intrinsic size,
    // never above the 8192-dot cap), so vector art is drawn at device resolution
    // instead of being upscaled from its 96-dpi preview.
    let size = tree.size();
    let intrinsic_w = size.width().ceil().max(1.0) as u32;
    let intrinsic_h = size.height().ceil().max(1.0) as u32;
    if intrinsic_w > 8192 || intrinsic_h > 8192 {
        return Err(RenderError::Image(format!(
            "{id}: SVG intrinsic size {intrinsic_w}x{intrinsic_h} exceeds 8192x8192"
        )));
    }
    let (scale, w, h) = svg_render_size(intrinsic_w, intrinsic_h, target_px);
    let mut pixmap = resvg::tiny_skia::Pixmap::new(w, h)
        .ok_or_else(|| RenderError::Image(format!("{id}: SVG surface {w}x{h}")))?;
    pixmap.fill(resvg::tiny_skia::Color::WHITE);
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale as f32, scale as f32),
        &mut pixmap.as_mut(),
    );
    let data: Vec<u8> = pixmap
        .pixels()
        .iter()
        .flat_map(|p| [p.red(), p.green(), p.blue(), p.alpha()])
        .collect();
    Ok(Decoded::Rgba {
        width: w,
        height: h,
        data,
    })
}

/// Scale a decoded image to the frame per its fit mode and dither to a 1-bit mask.
pub(crate) fn to_mask(
    el: &ImageElement,
    gray: &Gray,
    frame_w: u32,
    frame_h: u32,
) -> Result<Bitmap, RenderError> {
    if frame_w == 0 || frame_h == 0 {
        return Err(RenderError::InvalidDocument(
            "image frame must be positive".into(),
        ));
    }
    // The frame is in dots; `scale_gray` works in pixels = dots.
    let (dest_w, dest_h, crop) = match el.fit {
        ImageFit::Stretch => (frame_w, frame_h, None),
        ImageFit::Contain => {
            let s = (frame_w as f64 / gray.width.max(1) as f64)
                .min(frame_h as f64 / gray.height.max(1) as f64);
            (
                ((gray.width as f64 * s).round() as u32).clamp(1, frame_w),
                ((gray.height as f64 * s).round() as u32).clamp(1, frame_h),
                None,
            )
        }
        ImageFit::Cover => {
            let s = (frame_w as f64 / gray.width.max(1) as f64)
                .max(frame_h as f64 / gray.height.max(1) as f64);
            let scaled_w = ((gray.width as f64 * s).round() as u32).max(frame_w);
            let scaled_h = ((gray.height as f64 * s).round() as u32).max(frame_h);
            let x = scaled_w.saturating_sub(frame_w) / 2;
            let y = scaled_h.saturating_sub(frame_h) / 2;
            (frame_w, frame_h, Some((x, y, scaled_w, scaled_h)))
        }
    };
    let (alloc_w, alloc_h) = crop.map(|(_, _, w, h)| (w, h)).unwrap_or((dest_w, dest_h));
    if u64::from(alloc_w) * u64::from(alloc_h) > 64 * 1024 * 1024 {
        return Err(RenderError::TooLarge("scaled image exceeds 64 MiB".into()));
    }
    let scaled = match crop {
        Some((cx, cy, sw, sh)) => {
            let full = scale::scale_gray(gray, sw, sh);
            let mut data = Vec::with_capacity(frame_w as usize * frame_h as usize);
            for y in 0..frame_h {
                for x in 0..frame_w {
                    let idx = (y + cy) as usize * sw as usize + (cx + x) as usize;
                    data.push(full.data.get(idx).copied().unwrap_or(255));
                }
            }
            Gray {
                width: frame_w,
                height: frame_h,
                data,
            }
        }
        None => scale::scale_gray(gray, dest_w, dest_h),
    };

    // Dither to 1-bit. Default: Ordered (matches `DEFAULT_DITHER`); the editor's
    // photo/line-art heuristic sets `dither` explicitly.
    let kind = match el.dither {
        Some(reyin_model::options::Dither::Threshold { level }) => {
            reyin_formats::Dither::Threshold { level }
        }
        Some(reyin_model::options::Dither::Ordered) => reyin_formats::Dither::Ordered,
        Some(reyin_model::options::Dither::FloydSteinberg) => reyin_formats::Dither::FloydSteinberg,
        Some(reyin_model::options::Dither::Atkinson) => reyin_formats::Dither::Atkinson,
        None => reyin_formats::Dither::Ordered,
    };
    let mut ditherer = reyin_formats::ditherer(kind, scaled.width);
    let mut bits = Vec::new();
    let band = GrayBand {
        y: 0,
        rows: scaled.height,
        width: scaled.width,
        stride: scaled.width as usize,
        data: &scaled.data,
    };
    let info = ditherer.band(&band, &mut bits);
    let mut bitmap = Bitmap::blank(info.width, info.rows);
    for y in 0..info.rows {
        for x in 0..info.width {
            let byte = bits[(y as usize) * info.stride + (x as usize) / 8];
            if byte & (0x80 >> (x % 8)) != 0 {
                bitmap.set_dot(x, y);
            }
        }
    }
    Ok(bitmap)
}

#[cfg(test)]
mod tests {
    use super::*;
    use reyin_model::geometry::{Rect, Rotation};
    use reyin_model::label::ElementCommon;
    use reyin_model::units::Um;

    fn el() -> ImageElement {
        ImageElement {
            common: ElementCommon {
                id: "svg".into(),
                frame: Rect {
                    x: Um(0),
                    y: Um(0),
                    w: Um(10_000),
                    h: Um(10_000),
                },
                rotation: Rotation::R0,
                locked: false,
                hidden: false,
                print_if: None,
            },
            source: "sha256:svg".into(),
            fit: ImageFit::Stretch,
            dither: None,
            threshold: None,
        }
    }

    #[test]
    fn svg_is_rasterized_at_the_target_device_size() {
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect x="4" width="2" height="10" fill="black"/></svg>"#;
        let intrinsic = decode(&el(), svg, None).expect("intrinsic");
        assert_eq!((intrinsic.width, intrinsic.height), (10, 10));
        // A 100x50-dot frame renders at the larger scale, preserving aspect.
        let device = decode(&el(), svg, Some((100, 50))).expect("device size");
        assert_eq!((device.width, device.height), (100, 100));
        // The vector is actually drawn at that scale: the 2/10-wide black stripe
        // becomes columns 40..60, not a 10x10 drawing in the corner.
        let px = |gray: &Gray, x: u32, y: u32| gray.data[(y * gray.width + x) as usize];
        assert_eq!(px(&device, 50, 50), 0, "stripe drawn at device scale");
        assert_eq!(px(&device, 50, 5), 0, "stripe spans the full height");
        assert_eq!(px(&device, 10, 50), 255, "outside the stripe is white");
        assert_eq!(px(&device, 5, 5), 255, "top-left stays white");
        // A frame smaller than the intrinsic size keeps the intrinsic raster.
        let untouched = decode(&el(), svg, Some((5, 5))).expect("intrinsic");
        assert_eq!((untouched.width, untouched.height), (10, 10));
    }

    #[test]
    fn svg_render_size_bounds_upscales() {
        assert_eq!(svg_render_size(10, 10, None), (1.0, 10, 10));
        assert_eq!(svg_render_size(10, 10, Some((100, 50))), (10.0, 100, 100));
        // The area cap binds before the per-axis cap for a small square.
        let (scale, w, h) = svg_render_size(10, 10, Some((100_000, 100_000)));
        assert_eq!((w, h), (4096, 4096));
        assert!((scale - 409.6).abs() < 1e-6, "{scale}");
        // The per-axis cap binds for a thin, tall intrinsic size.
        let (_, w, h) = svg_render_size(1, 8000, Some((100_000, 100_000)));
        assert_eq!(h, 8192);
        assert!(w <= 8192, "{w}");
        // A target smaller than intrinsic keeps the intrinsic raster.
        assert_eq!(svg_render_size(10, 10, Some((5, 5))), (1.0, 10, 10));
    }
}
