//! Preview PNG: the exact 1-bit raster as a PNG, optionally upscaled with guides.

use reyin_model::error::{Error, ErrorCode};
use reyin_model::geometry::{DotRect, Rotation};

use crate::layout::Layout;
use crate::raster::compose_page;
use crate::target::PreviewOptions;

/// Render the preview PNG. `scale` upscales nearest-neighbour; `guides` draws the
/// safe area (dashed) and the page edge; `show_unprintable` shades everything
/// outside the safe area light gray.
pub(crate) fn preview_png(layout: &Layout, opts: PreviewOptions) -> Result<Vec<u8>, Error> {
    preview_png_inner(layout, opts, false)
}

/// Encode the print raster as a PNG after verifying every drawn QR symbol.
pub(crate) fn print_png(layout: &Layout, opts: PreviewOptions) -> Result<Vec<u8>, Error> {
    preview_png_inner(layout, opts, true)
}

fn preview_png_inner(
    layout: &Layout,
    opts: PreviewOptions,
    verify_qr: bool,
) -> Result<Vec<u8>, Error> {
    if opts.scale == 0 {
        return Err(Error::new(
            ErrorCode::EInvalidDocument,
            "preview scale must be >= 1",
        ));
    }
    // Preview pixels are the print raster, but the QR decode is a print-path check:
    // previews must also show overlapped or mid-edit symbols.
    let page = compose_page(layout, verify_qr)?;
    let (w, h) = (page.width(), page.height());
    let scale = u32::from(opts.scale);
    let (out_w, out_h) = (
        w.checked_mul(scale)
            .ok_or_else(|| Error::new(ErrorCode::EDocumentTooLarge, "preview too large"))?,
        h.checked_mul(scale)
            .ok_or_else(|| Error::new(ErrorCode::EDocumentTooLarge, "preview too large"))?,
    );

    // 1-bit → monochrome RGB (0 = black ink, 255 = white paper), then upscale.
    let bytes = (out_w as usize)
        .checked_mul(out_h as usize)
        .and_then(|n| n.checked_mul(3))
        .filter(|&n| n <= 64 * 1024 * 1024)
        .ok_or_else(|| Error::new(ErrorCode::EDocumentTooLarge, "preview exceeds 64 MiB"))?;
    let mut rgb = vec![255u8; bytes];
    for y in 0..h {
        for x in 0..w {
            if page.dot(x, y) {
                for dy in 0..scale {
                    for dx in 0..scale {
                        let px = (x * scale + dx) as usize;
                        let py = (y * scale + dy) as usize;
                        let i = (py * out_w as usize + px) * 3;
                        rgb[i] = 0;
                        rgb[i + 1] = 0;
                        rgb[i + 2] = 0;
                    }
                }
            }
        }
    }

    // Guides and shading operate in page coordinates.
    if opts.guides || opts.show_unprintable {
        let safe = rotated_safe(layout);
        if opts.show_unprintable {
            shade_outside(&mut rgb, out_w, out_h, scale, safe);
        }
        if opts.guides {
            draw_dashed_rect(&mut rgb, out_w, out_h, scale, safe);
        }
    }

    encode_rgb(&rgb, out_w, out_h)
}

/// The safe-area rect transformed into (possibly rotated) page coordinates.
fn rotated_safe(layout: &Layout) -> DotRect {
    let (gw, len) = (layout.grid_width, layout.cell.1);
    let DotRect { x, y, w, h } = layout.safe;
    match layout.rotation {
        Rotation::R0 => layout.safe,
        Rotation::R90 => DotRect {
            x: len.saturating_sub(y + h),
            y: x,
            w: h,
            h: w,
        },
        Rotation::R180 => DotRect {
            x: gw.saturating_sub(x + w),
            y: len.saturating_sub(y + h),
            w,
            h,
        },
        Rotation::R270 => DotRect {
            x: y,
            y: gw.saturating_sub(x + w),
            w: h,
            h: w,
        },
    }
}

fn shade_outside(rgb: &mut [u8], w: u32, h: u32, scale: u32, safe: DotRect) {
    for py in 0..h {
        for px in 0..w {
            let in_safe = px >= safe.x * scale
                && px < (safe.x + safe.w) * scale
                && py >= safe.y * scale
                && py < (safe.y + safe.h) * scale;
            if in_safe {
                continue;
            }
            let i = (py as usize * w as usize + px as usize) * 3;
            if rgb[i] == 255 {
                rgb[i] = 191;
                rgb[i + 1] = 191;
                rgb[i + 2] = 191;
            }
        }
    }
}

fn draw_dashed_rect(rgb: &mut [u8], w: u32, h: u32, scale: u32, r: DotRect) {
    let (x0, y0) = (r.x * scale, r.y * scale);
    let (x1, y1) = ((r.x + r.w) * scale, (r.y + r.h) * scale);
    for x in x0..x1.min(w) {
        for y in [y0, y1.saturating_sub(1)] {
            if y < h && (x + y) % 4 < 2 {
                let i = (y as usize * w as usize + x as usize) * 3;
                rgb[i] = 128;
                rgb[i + 1] = 128;
                rgb[i + 2] = 128;
            }
        }
    }
    for y in y0..y1.min(h) {
        for x in [x0, x1.saturating_sub(1)] {
            if x < w && (x + y) % 4 < 2 {
                let i = (y as usize * w as usize + x as usize) * 3;
                rgb[i] = 128;
                rgb[i + 1] = 128;
                rgb[i + 2] = 128;
            }
        }
    }
}

fn encode_rgb(rgb: &[u8], w: u32, h: u32) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, w, h);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fastest);
    let mut writer = encoder
        .write_header()
        .map_err(|e| Error::new(ErrorCode::EInternal, format!("PNG header: {e}")))?;
    writer
        .write_image_data(rgb)
        .map_err(|e| Error::new(ErrorCode::EInternal, format!("PNG encode: {e}")))?;
    drop(writer);
    Ok(out)
}
