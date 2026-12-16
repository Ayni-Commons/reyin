//! Page composition: replay the display list into a 1-bit page bitmap, then rotate
//! and slice it into bands.
//!
//! Vector shapes go through `tiny-skia` per 256-row strip (alpha = ink, thresholded
//! at 50 %); prepared 1-bit masks are OR-ed directly. Interleaving is preserved by
//! flushing pending shape ink before each mask blit.

use reyin_model::error::{Error, ErrorCode};
use reyin_model::label::Fill;
use reyin_model::raster::RasterBand;

use crate::bitmap::Bitmap;
use crate::layout::{Item, Layout, Shape, ShapeKind};

/// Strip height for vector compositing (bounds RGBA working memory).
const STRIP_ROWS: u32 = 256;

/// Compose the full (unrotated-cell-space → rotated-device) page bitmap.
/// The vertical ink span of one display-list item in cell dots. Masks use their
/// exact top and height; shapes include half the stroke plus one dot of slack.
/// A line spans both endpoints (it can point up, including after rotation).
fn item_vertical_span(item: &Item) -> (i64, i64) {
    match item {
        Item::Blit { y, mask, .. } => (*y, *y + i64::from(mask.height())),
        Item::Shape(shape) => {
            let pad = i64::from(shape.stroke) / 2 + 1;
            if let ShapeKind::Line { y2, .. } = shape.kind {
                let end = shape.y + y2;
                (shape.y.min(end) - pad, shape.y.max(end) + pad)
            } else {
                (shape.y - pad, shape.y + i64::from(shape.h) + pad)
            }
        }
    }
}

pub(crate) fn compose_page(layout: &Layout, verify_qr: bool) -> Result<Bitmap, Error> {
    #[cfg(test)]
    if PANIC_NEXT_COMPOSE.replace(false) {
        panic!("injected composition bug");
    }
    let (grid_w, length) = (layout.grid_width, layout.cell.1);
    let max_bytes = (u128::from(grid_w) * u128::from(length) / 8 + u128::from(length)) as usize;
    let mut page = Bitmap::new(grid_w, length, max_bytes.max(1))
        .map_err(|e| Error::new(ErrorCode::EDocumentTooLarge, e.to_string()))?;

    let mut strip_start = 0u32;
    while strip_start < length {
        let rows = STRIP_ROWS.min(length - strip_start);
        compose_strip(layout, strip_start, rows, &mut page)?;
        strip_start += rows;
    }

    // Verify every drawn QR symbol before the page is released. This decodes the
    // rasterized region exactly as printed (logo, rotation and offsets included),
    // so a symbol that cannot be scanned fails the job instead of printing. The
    // preview path skips the decode: its pixels are identical, but an editor must
    // still be able to show a QR that is overlapped or being edited.
    if verify_qr {
        verify_qr_checks(layout, &page)?;
    }

    Ok(match layout.rotation {
        reyin_model::geometry::Rotation::R0 => page,
        rot => page.rotated(rot),
    })
}

#[cfg(test)]
thread_local! {
    /// Test hook: make the next composition on this thread panic, standing in for a
    /// rasterizer or decoder bug reached by one hostile label.
    pub(crate) static PANIC_NEXT_COMPOSE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Total dots across all QR verification regions on one page. Bounds the decode
/// work and transient buffers independently of how cleverly frames are packed.
const QR_VERIFY_BUDGET_DOTS: u64 = 16_000_000;

/// Decode each drawn QR symbol from the composed page and check its payload.
fn verify_qr_checks(layout: &Layout, page: &Bitmap) -> Result<(), Error> {
    let mut budget = QR_VERIFY_BUDGET_DOTS;
    for check in &layout.qr_checks {
        let frame = check.frame;
        if frame.w == 0 || frame.h == 0 {
            continue;
        }
        let dots = u64::from(frame.w) * u64::from(frame.h);
        if dots > budget {
            return Err(Error::new(
                ErrorCode::EDocumentTooLarge,
                "QR verification exceeds the per-page budget",
            ));
        }
        budget -= dots;
        let stride = frame.w.div_ceil(8) as usize;
        let mut data = vec![0u8; stride.saturating_mul(frame.h as usize)];
        for y in 0..frame.h {
            for x in 0..frame.w {
                let px = frame.x.saturating_add(x);
                let py = frame.y.saturating_add(y);
                if px < page.width() && py < page.height() && page.dot(px, py) {
                    data[y as usize * stride + x as usize / 8] |= 0x80 >> (x % 8);
                }
            }
        }
        let region = reyin_qr::RasterRegion {
            width: reyin_model::units::Dots(frame.w),
            height: reyin_model::units::Dots(frame.h),
            stride,
            data: &data,
        };
        let expected = reyin_qr::EncodedPayload {
            data: (*check.data).clone(),
            eci_utf8: check.eci_utf8,
        };
        if let Err(failure) = reyin_qr::verify(&region, &expected) {
            let variant = match &failure {
                reyin_qr::VerifyFailure::Undecodable { variant }
                | reyin_qr::VerifyFailure::ContentMismatch { variant, .. } => variant.name(),
            };
            return Err(Error::new(
                failure.error_code(),
                format!(
                    "QR element {} failed print verification ({variant})",
                    check.id
                ),
            ));
        }
    }
    Ok(())
}

/// Compose one horizontal strip of the page.
#[allow(unused_assignments)]
fn compose_strip(layout: &Layout, strip_y: u32, rows: u32, page: &mut Bitmap) -> Result<(), Error> {
    let grid_w = layout.grid_width;
    let mut pixmap = tiny_skia::Pixmap::new(grid_w, rows).ok_or_else(|| {
        Error::new(
            ErrorCode::EDocumentTooLarge,
            format!("vector strip {grid_w}x{rows}"),
        )
    })?;
    let mut shapes_pending = false;

    let cell_at = |idx: usize| -> (i64, &[Item]) {
        let dx = layout.cell_pitch as i64 * idx as i64;
        if layout.cells.len() == 1 {
            (dx, &layout.cells[0])
        } else {
            (dx, &layout.cells[idx])
        }
    };

    macro_rules! flush {
        ($pixmap:expr, $pending:expr) => {
            if $pending {
                for row in 0..rows {
                    for x in 0..grid_w {
                        let ink = $pixmap
                            .pixel(x, row)
                            .is_some_and(|px| u16::from(px.alpha()) >= 128);
                        if ink {
                            page.set_dot(x, strip_y + row);
                        }
                    }
                }
                $pixmap.fill(tiny_skia::Color::from_rgba8(0, 0, 0, 0));
                $pending = false;
            }
        };
    }

    let cell_count = if layout.cells.len() == 1 {
        usize::from(layout.across)
    } else {
        layout.cells.len()
    };
    let strip_end = i64::from(strip_y) + i64::from(rows);
    for cell in 0..cell_count {
        let (dx, items) = cell_at(cell);
        for item in items.iter() {
            // Skip items that cannot touch this strip: traversal is O(strips x
            // items), and most items on a tall label are far from any strip.
            //
            // A culled Blit no longer forces a shape flush; that is safe because
            // shapes are rasterized with anti-aliasing off, so every shape pixel is
            // 0 or 255 and black-over-black order is irrelevant.
            let (top, bottom) = item_vertical_span(item);
            if bottom <= i64::from(strip_y) || top >= strip_end {
                continue;
            }
            match item {
                Item::Blit { x, y, mask } => {
                    flush!(pixmap, shapes_pending);
                    // blit_or addresses the page bitmap in absolute rows (OR is
                    // idempotent, so strip overlap re-draws are harmless).
                    page.blit_or(mask, *x + dx, *y);
                }
                Item::Shape(shape) => {
                    draw_shape(shape, dx, strip_y, &mut pixmap);
                    shapes_pending = true;
                }
            }
        }
    }
    flush!(pixmap, shapes_pending);
    Ok(())
}

fn draw_shape(shape: &Shape, dx: i64, strip_y: u32, pixmap: &mut tiny_skia::Pixmap) {
    let x = shape.x as f32 + dx as f32;
    let y = shape.y as f32 - strip_y as f32;
    let w = shape.w as f32;
    let h = shape.h as f32;
    let Some(rect) = tiny_skia::Rect::from_xywh(x, y, w.max(0.0), h.max(0.0)) else {
        return;
    };

    let path: tiny_skia::Path = match shape.kind {
        ShapeKind::Rect if shape.radius > 0 => rounded_rect_path(rect, shape.radius as f32),
        ShapeKind::Rect => tiny_skia::PathBuilder::from_rect(rect),
        ShapeKind::Ellipse => {
            let mut b = tiny_skia::PathBuilder::new();
            b.push_oval(rect);
            match b.finish() {
                Some(p) => p,
                None => return,
            }
        }
        ShapeKind::Line { x2, y2 } => {
            let mut b = tiny_skia::PathBuilder::new();
            b.move_to(x, y);
            b.line_to(x + x2 as f32, y + y2 as f32);
            match b.finish() {
                Some(p) => p,
                None => return,
            }
        }
    };

    let mut paint = tiny_skia::Paint::default();
    paint.set_color(tiny_skia::Color::BLACK);
    paint.anti_alias = false;
    let transform = tiny_skia::Transform::identity();

    let mut canvas = pixmap.as_mut();
    match shape.fill {
        Fill::None => {}
        // Hatch arrives as a prepared mask (tiny-skia 0.11 has no clip path).
        Fill::Hatch => {}
        Fill::Black => {
            canvas.fill_path(&path, &paint, tiny_skia::FillRule::Winding, transform, None);
        }
    }
    if shape.stroke > 0 {
        let stroke = tiny_skia::Stroke {
            width: shape.stroke as f32,
            ..Default::default()
        };
        // A rectangle or ellipse is stroked on the inside of its frame, like a
        // CSS border box, so the printed outline is exactly `w` x `h` dots. A
        // stroke centred on the frame edge printed (w + stroke) x (h + stroke)
        // dots and lost the right and bottom edges of a full-label border.
        let outline = match shape.kind {
            ShapeKind::Line { .. } => Some(Outline::Stroke(path.clone())),
            _ => inset_outline(shape, rect),
        };
        match outline {
            Some(Outline::Stroke(p)) => {
                canvas.stroke_path(&p, &paint, &stroke, transform, None);
            }
            Some(Outline::Solid) => {
                let whole = tiny_skia::PathBuilder::from_rect(rect);
                canvas.fill_path(
                    &whole,
                    &paint,
                    tiny_skia::FillRule::Winding,
                    transform,
                    None,
                );
            }
            None => {}
        }
    }
}

/// What to draw for the outline of a rectangle or ellipse.
enum Outline {
    /// Stroke this path (the frame inset by half the stroke width).
    Stroke(tiny_skia::Path),
    /// The stroke is at least as wide as the frame: fill the whole frame.
    Solid,
}

/// The outline of a rectangle or ellipse, drawn inside its frame.
fn inset_outline(shape: &Shape, rect: tiny_skia::Rect) -> Option<Outline> {
    let half = shape.stroke as f32 / 2.0;
    if rect.width() <= shape.stroke as f32 || rect.height() <= shape.stroke as f32 {
        // The stroke covers the whole frame.
        return Some(Outline::Solid);
    }
    let inner = tiny_skia::Rect::from_xywh(
        rect.left() + half,
        rect.top() + half,
        rect.width() - shape.stroke as f32,
        rect.height() - shape.stroke as f32,
    )?;
    let path = match shape.kind {
        ShapeKind::Rect if shape.radius > 0 => {
            rounded_rect_path(inner, (shape.radius as f32 - half).max(0.0))
        }
        ShapeKind::Rect => tiny_skia::PathBuilder::from_rect(inner),
        ShapeKind::Ellipse => {
            let mut b = tiny_skia::PathBuilder::new();
            b.push_oval(inner);
            b.finish()?
        }
        ShapeKind::Line { .. } => return None,
    };
    Some(Outline::Stroke(path))
}

/// A rounded rectangle as four lines + four quadratic arcs (tiny-skia 0.11 has no
/// `RoundedRect`; quads with the circle kappa are visually identical at 1 bit).
fn rounded_rect_path(rect: tiny_skia::Rect, r: f32) -> tiny_skia::Path {
    // One quadratic per corner with the control point at the tangent
    // intersection: the curve stays within ~0.3r of a true quarter arc,
    // invisible on the 1-bit grid.
    let (x0, y0, x1, y1) = (rect.left(), rect.top(), rect.right(), rect.bottom());
    let mut b = tiny_skia::PathBuilder::new();
    b.move_to(x0 + r, y0);
    b.line_to(x1 - r, y0);
    b.quad_to(x1, y0, x1, y0 + r);
    b.line_to(x1, y1 - r);
    b.quad_to(x1, y1, x1 - r, y1);
    b.line_to(x0 + r, y1);
    b.quad_to(x0, y1, x0, y1 - r);
    b.line_to(x0, y0 + r);
    b.quad_to(x0, y0, x0 + r, y0);
    b.close();
    b.finish()
        .unwrap_or_else(|| tiny_skia::PathBuilder::from_rect(rect))
}

/// Slice a composed page into bands and feed `sink`.
pub(crate) fn bands(
    page: &Bitmap,
    band_rows: u32,
    mut sink: impl FnMut(RasterBand<'_>) -> Result<(), Error>,
) -> Result<(), Error> {
    if band_rows == 0 {
        return Err(Error::new(
            ErrorCode::EInvalidDocument,
            "band_rows must be >= 1",
        ));
    }
    let mut y = 0u32;
    while y < page.height() {
        let rows = band_rows.min(page.height() - y);
        // Slicing is ours and guarded like composition; the sink is the caller's
        // and runs outside the guard, so its own panics keep unwinding.
        let band = crate::refuse_on_panic(|| {
            let start = y as usize * page.stride();
            let end = start + rows as usize * page.stride();
            let band = RasterBand {
                y,
                rows,
                width: page.width(),
                stride: page.stride(),
                data: &page.data()[start..end],
            };
            band.validate()?;
            Ok(band)
        })?;
        sink(band)?;
        y += rows;
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use reyin_model::label::Fill;

    fn shape(kind: ShapeKind, y: i64, h: u32, stroke: u32) -> Item {
        Item::Shape(Shape {
            kind,
            x: 0,
            y,
            w: 10,
            h,
            stroke,
            fill: Fill::None,
            radius: 0,
        })
    }

    #[test]
    fn item_spans_cover_the_ink_for_every_item_kind() {
        // Masks use their exact top and height, including negative offsets.
        let blit = Item::Blit {
            x: 0,
            y: -10,
            mask: Bitmap::blank(4, 4),
        };
        assert_eq!(item_vertical_span(&blit), (-10, -6));

        // Upward line: the ink spans both endpoints, not just the frame top.
        let up = shape(ShapeKind::Line { x2: 0, y2: -100 }, 300, 100, 2);
        assert_eq!(item_vertical_span(&up), (198, 302));
        // Downward line.
        let down = shape(ShapeKind::Line { x2: 0, y2: 200 }, 100, 200, 2);
        assert_eq!(item_vertical_span(&down), (98, 302));
        // A stroke adds half its width plus one dot of slack on both sides.
        let rect = shape(ShapeKind::Rect, 0, 10, 10);
        assert_eq!(item_vertical_span(&rect), (-6, 16));
    }
}
