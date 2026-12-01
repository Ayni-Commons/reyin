//! Ditherers that convert grey bands to 1-bit bands.

use reyin_model::raster::GrayBand;

/// Dithering algorithm.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Dither {
    /// Threshold at the given level (default 128).
    Threshold {
        /// Grey value below which a pixel becomes black.
        level: u8,
    },
    /// 8×8 Bayer ordered dither.
    Ordered,
    /// Floyd-Steinberg error diffusion.
    FloydSteinberg,
    /// Atkinson error diffusion.
    Atkinson,
}

impl Default for Dither {
    fn default() -> Self {
        Self::Threshold { level: 128 }
    }
}

/// Convert grey bands to 1-bit bands.
pub trait Ditherer: Send {
    /// Dither one band. `out` is packed MSB-first, 1 = black.
    fn band(&mut self, gray: &GrayBand<'_>, out: &mut Vec<u8>) -> RasterBandInfo;
}

/// Create a ditherer for the given width.
pub fn ditherer(kind: Dither, width: u32) -> Box<dyn Ditherer> {
    match kind {
        Dither::Threshold { level } => Box::new(ThresholdDitherer { level }),
        Dither::Ordered => Box::new(OrderedDitherer),
        Dither::FloydSteinberg => Box::new(ErrorDiffusionDitherer::floyd_steinberg(width)),
        Dither::Atkinson => Box::new(ErrorDiffusionDitherer::atkinson(width)),
    }
}

/// Information about a produced 1-bit band.
#[derive(Copy, Clone, Debug)]
pub struct RasterBandInfo {
    /// First row of the band.
    pub y: u32,
    /// Rows in the band.
    pub rows: u32,
    /// Width in dots.
    pub width: u32,
    /// Bytes per row.
    pub stride: usize,
}

impl RasterBandInfo {
    /// Minimum stride for a width.
    pub const fn min_stride(width: u32) -> usize {
        (width as usize).div_ceil(8)
    }
}

fn packed_stride(width: u32) -> usize {
    RasterBandInfo::min_stride(width)
}

fn set_bit(out: &mut [u8], stride: usize, x: u32, y: u32) {
    out[y as usize * stride + (x as usize / 8)] |= 0x80 >> (x % 8);
}

struct ThresholdDitherer {
    level: u8,
}

impl Ditherer for ThresholdDitherer {
    fn band(&mut self, gray: &GrayBand<'_>, out: &mut Vec<u8>) -> RasterBandInfo {
        let stride = packed_stride(gray.width);
        out.resize(stride * gray.rows as usize, 0);
        for y in 0..gray.rows {
            for x in 0..gray.width {
                let px = gray.data[y as usize * gray.stride + x as usize];
                if px < self.level {
                    set_bit(out, stride, x, y);
                }
            }
        }
        RasterBandInfo {
            y: gray.y,
            rows: gray.rows,
            width: gray.width,
            stride,
        }
    }
}

struct OrderedDitherer;

impl Ditherer for OrderedDitherer {
    fn band(&mut self, gray: &GrayBand<'_>, out: &mut Vec<u8>) -> RasterBandInfo {
        let stride = packed_stride(gray.width);
        out.resize(stride * gray.rows as usize, 0);
        for y in 0..gray.rows {
            for x in 0..gray.width {
                let px = gray.data[y as usize * gray.stride + x as usize];
                let threshold = BAYER_8X8[(y as usize % 8) * 8 + (x as usize % 8)];
                if px < threshold {
                    set_bit(out, stride, x, y);
                }
            }
        }
        RasterBandInfo {
            y: gray.y,
            rows: gray.rows,
            width: gray.width,
            stride,
        }
    }
}

/// 8×8 Bayer matrix scaled to 0..255, inverted so `px < threshold` means black.
const BAYER_8X8: [u8; 64] = [
    255, 127, 223, 95, 247, 119, 215, 87, 63, 191, 31, 159, 55, 183, 23, 151, 207, 79, 239, 111,
    199, 71, 231, 103, 15, 143, 47, 175, 7, 123, 39, 167, 243, 115, 211, 83, 251, 123, 219, 91, 51,
    179, 19, 147, 59, 187, 27, 155, 195, 67, 227, 99, 203, 75, 235, 107, 3, 131, 35, 163, 11, 139,
    43, 171,
];

struct ErrorDiffusionDitherer {
    /// Error carried from the previous row, one f64 per pixel.
    error: Vec<f64>,
    /// Which algorithm to use.
    kind: DiffusionKind,
    /// Y of the previous band; detects gaps.
    last_y: Option<u32>,
}

#[derive(Copy, Clone, Debug)]
enum DiffusionKind {
    FloydSteinberg,
    Atkinson,
}

impl ErrorDiffusionDitherer {
    fn new(width: u32, kind: DiffusionKind) -> Self {
        Self {
            error: vec![0.0; width as usize],
            kind,
            last_y: None,
        }
    }

    fn floyd_steinberg(width: u32) -> Self {
        Self::new(width, DiffusionKind::FloydSteinberg)
    }

    fn atkinson(width: u32) -> Self {
        Self::new(width, DiffusionKind::Atkinson)
    }
}

impl Ditherer for ErrorDiffusionDitherer {
    fn band(&mut self, gray: &GrayBand<'_>, out: &mut Vec<u8>) -> RasterBandInfo {
        let stride = packed_stride(gray.width);
        out.resize(stride * gray.rows as usize, 0);
        out.fill(0);

        // If there is a gap from the previous band, the carried error is stale.
        if self.last_y.is_some_and(|ly| ly + 1 != gray.y) {
            self.error.fill(0.0);
        }
        self.last_y = Some(gray.y + gray.rows - 1);

        let w = gray.width as usize;
        let mut next_row_error = vec![0.0; w];

        for y in 0..gray.rows {
            let row_start = y as usize * gray.stride;
            let mut current_row_error = 0.0;
            // Floyd–Steinberg scans serpentine: odd rows go right to left.
            let reversed =
                matches!(self.kind, DiffusionKind::FloydSteinberg) && (gray.y + y) % 2 == 1;

            for xi in 0..w {
                let x = if reversed { w - 1 - xi } else { xi };
                let value = f64::from(gray.data[row_start + x]) + self.error[x] + current_row_error;
                let black = value < 128.0;
                let quant = if black { 0.0 } else { 255.0 };
                let err = value - quant;
                if black {
                    set_bit(out, stride, x as u32, y);
                }
                match self.kind {
                    DiffusionKind::FloydSteinberg => {
                        // 7/16 to the next pixel on the current row (scan
                        // direction), 5/16 straight down, 3/16 and 1/16 to the
                        // diagonal pixels below.
                        current_row_error = err * 7.0 / 16.0;
                        next_row_error[x] += err * 5.0 / 16.0;
                        let (near, far) = if reversed {
                            (x.checked_add(1), x.wrapping_sub(1))
                        } else {
                            (x.checked_sub(1), x + 1)
                        };
                        if let Some(n) = near.filter(|&n| n < w) {
                            next_row_error[n] += err * 3.0 / 16.0;
                        }
                        if far < w {
                            next_row_error[far] += err * 1.0 / 16.0;
                        }
                    }
                    DiffusionKind::Atkinson => {
                        let frac = err / 8.0;
                        // right and right+2 on current row, right on next row
                        current_row_error = frac;
                        if x + 1 < w {
                            next_row_error[x + 1] += frac;
                        }
                        if x + 2 < w {
                            // two rows ahead is not modeled; fold into next_row
                            next_row_error[x + 2] += frac;
                        }
                        next_row_error[x] += frac;
                        if x > 0 {
                            next_row_error[x - 1] += frac;
                        }
                    }
                }
            }
            std::mem::swap(&mut self.error, &mut next_row_error);
            next_row_error.fill(0.0);
        }

        RasterBandInfo {
            y: gray.y,
            rows: gray.rows,
            width: gray.width,
            stride,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gray_band(data: &[u8], width: u32, y: u32) -> GrayBand<'_> {
        GrayBand {
            y,
            rows: (data.len() / width as usize) as u32,
            width,
            stride: width as usize,
            data,
        }
    }

    #[test]
    fn threshold_respects_level() {
        let mut d = ditherer(Dither::Threshold { level: 128 }, 4);
        let data = [0, 127, 128, 255];
        let band = gray_band(&data, 4, 0);
        let mut out = Vec::new();
        d.band(&band, &mut out);
        assert_eq!(out, vec![0b1100_0000]); // pixels 0 and 1 are black
    }

    #[test]
    fn ordered_matches_bayer() {
        let mut d = ditherer(Dither::Ordered, 8);
        let data = [128u8; 64];
        let band = gray_band(&data, 8, 0);
        let mut out = Vec::new();
        d.band(&band, &mut out);
        // Pixels where threshold < 128 become black.
        let mut expected = vec![0u8; 8];
        for y in 0..8 {
            for x in 0..8 {
                if 128 < BAYER_8X8[y * 8 + x] {
                    expected[y] |= 0x80 >> x;
                }
            }
        }
        assert_eq!(out, expected);
    }

    #[test]
    fn band_boundaries_give_identical_output() {
        let width = 16u32;
        let rows = 16u32;
        let mut data = vec![0u8; (width * rows) as usize];
        for (i, px) in data.iter_mut().enumerate() {
            *px = ((i * 7) % 256) as u8;
        }
        let full = gray_band(&data, width, 0);
        let mut full_out = Vec::new();
        let mut d_full = ditherer(Dither::FloydSteinberg, width);
        d_full.band(&full, &mut full_out);

        for h in [1, 7, 256] {
            let mut d_band = ditherer(Dither::FloydSteinberg, width);
            let mut band_out = Vec::new();
            for y in (0..rows).step_by(h) {
                let h = h.min((rows - y) as usize);
                let sub = &data[y as usize * width as usize..(y as usize + h) * width as usize];
                let band = gray_band(sub, width, y);
                let mut chunk = Vec::new();
                d_band.band(&band, &mut chunk);
                band_out.extend_from_slice(&chunk);
            }
            assert_eq!(
                band_out, full_out,
                "band height {h} should match full-page dithering"
            );
        }
    }
}
