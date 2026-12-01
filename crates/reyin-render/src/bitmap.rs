//! Packed 1-bit bitmaps (MSB-first, 1 = black), the renderer's working primitive.

use crate::error::RenderError;

/// A packed 1-bit raster: `stride = ceil(width / 8)` bytes per row, MSB-first.
#[derive(Clone, Debug)]
pub(crate) struct Bitmap {
    width: u32,
    height: u32,
    stride: usize,
    data: Vec<u8>,
}

impl Bitmap {
    /// A zeroed (all white) bitmap. Fails closed with `TooLarge` when the allocation
    /// exceeds `max_bytes` or the dimensions overflow.
    pub(crate) fn new(width: u32, height: u32, max_bytes: usize) -> Result<Self, RenderError> {
        let stride = (width as usize)
            .checked_add(7)
            .and_then(|w| w.checked_div(8))
            .ok_or_else(|| {
                RenderError::TooLarge(format!("bitmap width {width} overflows stride"))
            })?;
        let bytes = stride
            .checked_mul(height as usize)
            .ok_or_else(|| RenderError::TooLarge(format!("bitmap {width}x{height} overflows")))?;
        if bytes > max_bytes {
            return Err(RenderError::TooLarge(format!(
                "bitmap {width}x{height} needs {bytes} bytes (limit {max_bytes})"
            )));
        }
        Ok(Self {
            width,
            height,
            stride,
            data: vec![0; bytes],
        })
    }

    pub(crate) fn width(&self) -> u32 {
        self.width
    }

    pub(crate) fn height(&self) -> u32 {
        self.height
    }

    pub(crate) fn stride(&self) -> usize {
        self.stride
    }

    pub(crate) fn data(&self) -> &[u8] {
        &self.data
    }

    /// Whether dot (`x`, `y`) is black; out of range reads white.
    pub(crate) fn dot(&self, x: u32, y: u32) -> bool {
        if x >= self.width || y >= self.height {
            return false;
        }
        self.data[(y as usize) * self.stride + (x as usize) / 8] & (0x80 >> (x % 8)) != 0
    }

    /// Set dot (`x`, `y`) to black. Out-of-range writes are ignored (clipping).
    pub(crate) fn set_dot(&mut self, x: u32, y: u32) {
        if x >= self.width || y >= self.height {
            return;
        }
        self.data[(y as usize) * self.stride + (x as usize) / 8] |= 0x80 >> (x % 8);
    }

    /// Set dot (`x`, `y`) to white. Out-of-range writes are ignored.
    pub(crate) fn clear_dot(&mut self, x: u32, y: u32) {
        if x >= self.width || y >= self.height {
            return;
        }
        self.data[(y as usize) * self.stride + (x as usize) / 8] &= !(0x80 >> (x % 8));
    }

    /// Fill a rectangle with black. Empty and out-of-range rectangles are fine.
    pub(crate) fn fill_rect(&mut self, x: u32, y: u32, w: u32, h: u32) {
        let Some(x_end) = x.checked_add(w) else {
            return;
        };
        let Some(y_end) = y.checked_add(h) else {
            return;
        };
        let x_end = x_end.min(self.width);
        let y_end = y_end.min(self.height);
        let x = x.min(self.width);
        let y = y.min(self.height);
        for row in y..y_end {
            for col in x..x_end {
                self.set_dot(col, row);
            }
        }
    }

    /// Blit `src` onto `self` at integer offset (`dx`, `dy`), OR-ing black dots
    /// (clipped to both bitmaps). Used for every prepared 1-bit element mask.
    pub(crate) fn blit_or(&mut self, src: &Bitmap, dx: i64, dy: i64) {
        let src_h = i64::from(src.height);
        let src_w = i64::from(src.width);
        let y_start = dy.max(0);
        let x_start = dx.max(0);
        let y_end = (dy + src_h).min(i64::from(self.height));
        let x_end = (dx + src_w).min(i64::from(self.width));
        if y_end <= y_start || x_end <= x_start {
            return;
        }
        for row in y_start..y_end {
            let src_row = (row - dy) as u32;
            let dst_row = row as u32;
            let sx0 = (x_start - dx) as u32;
            let sx1 = (x_end - dx) as u32;
            for x in sx0..sx1 {
                if src.dot(x, src_row) {
                    self.set_dot((i64::from(x) + dx) as u32, dst_row);
                }
            }
        }
    }

    /// Same as [`new`](Self::new) without the byte cap, for results whose size is
    /// already validated (e.g. rotating an existing bitmap or an encoded barcode,
    /// whose module count is bounded by the symbology).
    pub(crate) fn blank(width: u32, height: u32) -> Self {
        let stride = (width as usize).div_ceil(8);
        Self {
            width,
            height,
            stride,
            data: vec![0; stride * height as usize],
        }
    }

    /// Rotate by a quarter turn. `R90` is 90° clockwise in reading orientation
    /// (y down): the point right of the centre moves below it.
    pub(crate) fn rotated(&self, rotation: reyin_model::geometry::Rotation) -> Bitmap {
        use reyin_model::geometry::Rotation::{R0, R90, R180, R270};
        match rotation {
            R0 => self.clone(),
            R180 => {
                let mut out = Bitmap::blank(self.width, self.height);
                for y in 0..self.height {
                    for x in 0..self.width {
                        if self.dot(x, y) {
                            out.set_dot(self.width - 1 - x, self.height - 1 - y);
                        }
                    }
                }
                out
            }
            R90 | R270 => {
                let mut out = Bitmap::blank(self.height, self.width);
                for y in 0..self.height {
                    for x in 0..self.width {
                        if !self.dot(x, y) {
                            continue;
                        }
                        let (nx, ny) = if rotation == R90 {
                            (self.height - 1 - y, x)
                        } else {
                            (y, self.width - 1 - x)
                        };
                        out.set_dot(nx, ny);
                    }
                }
                out
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn dots_roundtrip_and_clip() {
        let mut b = Bitmap::new(10, 5, 1024).unwrap();
        b.set_dot(0, 0);
        b.set_dot(9, 4);
        b.set_dot(10, 0); // out of range: ignored
        assert!(b.dot(0, 0) && b.dot(9, 4));
        assert!(!b.dot(1, 0) && !b.dot(0, 1));
        assert!(!b.dot(10, 0));
        assert_eq!(b.stride(), 2);
        assert_eq!(b.data().len(), 10);
        b.clear_dot(0, 0);
        assert!(!b.dot(0, 0));
    }

    #[test]
    fn fill_rect_clips() {
        let mut b = Bitmap::new(4, 4, 1024).unwrap();
        b.fill_rect(2, 2, 10, 10); // overflows: clipped to 2x2
        assert!(b.dot(2, 2) && b.dot(3, 3));
        assert!(!b.dot(1, 2) && !b.dot(2, 1));
    }

    #[test]
    fn blit_or_offsets_and_clips() {
        let mut src = Bitmap::new(3, 3, 1024).unwrap();
        src.fill_rect(0, 0, 3, 3);
        let mut dst = Bitmap::new(6, 6, 1024).unwrap();
        dst.blit_or(&src, 2, 2);
        assert!(dst.dot(2, 2) && dst.dot(4, 4));
        assert!(!dst.dot(1, 1) && !dst.dot(5, 5));
        // Negative offset: only the bottom-right corner lands.
        let mut dst2 = Bitmap::new(4, 4, 1024).unwrap();
        dst2.blit_or(&src, -2, -2);
        assert!(dst2.dot(0, 0));
        assert!(!dst2.dot(1, 1));
    }

    #[test]
    fn rotations_are_quarter_turns() {
        let mut b = Bitmap::new(4, 2, 1024).unwrap();
        b.set_dot(3, 0); // top-right
        use reyin_model::geometry::Rotation;
        let r90 = b.rotated(Rotation::R90);
        assert_eq!((r90.width(), r90.height()), (2, 4));
        assert!(r90.dot(1, 3)); // cw: right edge becomes bottom edge
        let r270 = b.rotated(Rotation::R270);
        assert!(r270.dot(0, 0));
        let r180 = b.rotated(Rotation::R180);
        assert!(r180.dot(0, 1));
    }

    #[test]
    fn oversize_allocation_is_rejected() {
        assert!(Bitmap::new(100_000, 100_000, 1024).is_err());
        assert!(Bitmap::new(u32::MAX, u32::MAX, 1024).is_err());
    }
}
