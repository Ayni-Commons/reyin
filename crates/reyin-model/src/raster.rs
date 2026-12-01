//! 1-bit raster bands and the setup that drivers receive.

use crate::error::{Error, ErrorCode};
use crate::ids::JobId;
use crate::options::ResolvedOptions;
use crate::units::{Dots, Dpi};

/// One horizontal band of a 1-bit page. Packed MSB-first, 1 = black (heat).
#[derive(Copy, Clone, Debug)]
pub struct RasterBand<'a> {
    /// First row of the band, in dots from the page top.
    pub y: u32,
    /// Rows in the band (≥ 1).
    pub rows: u32,
    /// Width in dots.
    pub width: u32,
    /// Bytes per row, ≥ `ceil(width / 8)`.
    pub stride: usize,
    /// `rows * stride` bytes.
    pub data: &'a [u8],
}

/// An 8-bit greyscale band (0 = black, 255 = white) before dithering.
#[derive(Copy, Clone, Debug)]
pub struct GrayBand<'a> {
    /// First row of the band.
    pub y: u32,
    /// Rows in the band.
    pub rows: u32,
    /// Width in pixels.
    pub width: u32,
    /// Bytes per row, ≥ `width`.
    pub stride: usize,
    /// `rows * stride` bytes.
    pub data: &'a [u8],
}

impl<'a> RasterBand<'a> {
    /// Bytes needed for one row of `width` dots.
    pub const fn min_stride(width: u32) -> usize {
        (width as usize).div_ceil(8)
    }

    /// Check the band's shape. Drivers call this before reading `data`.
    pub fn validate(&self) -> Result<(), Error> {
        let need = (self.rows as usize).checked_mul(self.stride);
        if self.rows == 0
            || self.stride < Self::min_stride(self.width)
            || need != Some(self.data.len())
        {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!(
                    "raster band shape: rows {}, width {}, stride {}, {} bytes",
                    self.rows,
                    self.width,
                    self.stride,
                    self.data.len()
                ),
            ));
        }
        Ok(())
    }

    /// Row `i` (0-based within the band), `stride` bytes long, or `None` if out of range.
    pub fn row(&self, i: u32) -> Option<&'a [u8]> {
        if i >= self.rows {
            return None;
        }
        let start = (i as usize).checked_mul(self.stride)?;
        self.data.get(start..start.checked_add(self.stride)?)
    }

    /// Whether dot `x` of row `i` is black. Out-of-range dots are white.
    pub fn dot(&self, x: u32, i: u32) -> bool {
        if x >= self.width {
            return false;
        }
        self.row(i)
            .and_then(|r| r.get((x / 8) as usize))
            .is_some_and(|b| b & (0x80 >> (x % 8)) != 0)
    }

    /// Whether every dot of row `i` within `width` is white.
    pub fn row_is_blank(&self, i: u32) -> bool {
        (0..self.width).all(|x| !self.dot(x, i))
    }
}

/// Job-level setup handed to `Driver::new_job`.
#[derive(Clone, Debug, PartialEq)]
pub struct JobSetup {
    /// Job id.
    pub job: JobId,
    /// Resolved options.
    pub options: ResolvedOptions,
    /// Copies of each page.
    pub copies: u32,
    /// Page count, if known in advance.
    pub pages: Option<u32>,
    /// Job title (never contains secrets).
    pub title: String,
}

/// Page-level setup.
#[derive(Clone, Debug, PartialEq)]
pub struct PageSetup {
    /// 0-based page index within the job.
    pub index: u32,
    /// Printable raster width, bounded by the print head; not the physical stock width.
    pub width: Dots,
    /// Final printable raster length; for auto-length continuous media, the measured length.
    pub length: Dots,
    /// Resolution.
    pub dpi: Dpi,
    /// Options for this page.
    pub options: ResolvedOptions,
    /// Whether this is the last page.
    pub last: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_checks_shape() {
        let data = [0u8; 6];
        let ok = RasterBand {
            y: 0,
            rows: 2,
            width: 20,
            stride: 3,
            data: &data,
        };
        assert!(ok.validate().is_ok());
        assert!(RasterBand { rows: 3, ..ok }.validate().is_err());
        assert!(
            RasterBand {
                stride: 2,
                rows: 3,
                ..ok
            }
            .validate()
            .is_err()
        ); // stride < ceil(20/8)
        assert!(RasterBand { rows: 0, ..ok }.validate().is_err());
        assert!(
            RasterBand {
                stride: usize::MAX,
                ..ok
            }
            .validate()
            .is_err()
        ); // overflow
    }

    #[test]
    fn dots_are_msb_first() {
        let data = [0b1000_0001, 0b0100_0000];
        let b = RasterBand {
            y: 0,
            rows: 1,
            width: 10,
            stride: 2,
            data: &data,
        };
        assert!(b.dot(0, 0) && b.dot(7, 0) && b.dot(9, 0));
        assert!(!b.dot(1, 0) && !b.dot(8, 0));
        assert!(!b.dot(10, 0) && !b.dot(0, 1)); // out of range = white
        assert!(!b.row_is_blank(0));
        let blank = RasterBand {
            data: &[0, 0b0011_1111],
            ..b
        }; // padding bits beyond width ignored
        assert!(blank.row_is_blank(0));
    }
}
