//! Symbol matrix, raster regions and symbol geometry.

use reyin_model::units::Dots;

/// A QR symbol as a matrix of modules (`true` = dark).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QrMatrix {
    version: u8,
    /// Row-major, `size * size` entries.
    modules: Vec<bool>,
}

impl QrMatrix {
    /// Build a matrix from a version and row-major module list. Used by the fit pipeline.
    pub(crate) fn from_modules(version: u8, modules: Vec<bool>) -> Self {
        debug_assert_eq!(modules.len(), usize::from(symbol_size(version)).pow(2));
        Self { version, modules }
    }

    /// Convert an encoder symbol.
    pub(crate) fn from_qrcode(qr: &qrcodegen::QrCode) -> Self {
        let size = qr.size();
        let mut modules = Vec::with_capacity((size * size) as usize);
        for y in 0..size {
            for x in 0..size {
                modules.push(qr.get_module(x, y));
            }
        }
        Self::from_modules(qr.version().value(), modules)
    }

    /// QR version (1–40).
    pub fn version(&self) -> u8 {
        self.version
    }

    /// Modules per side (`17 + 4 * version`).
    pub fn size(&self) -> u8 {
        symbol_size(self.version)
    }

    /// Whether the module at (`x`, `y`) is dark; out of bounds is light.
    pub fn module(&self, x: u32, y: u32) -> bool {
        let size = u32::from(self.size());
        if x >= size || y >= size {
            return false;
        }
        self.modules[(y * size + x) as usize]
    }
}

/// Modules per side for a version (`17 + 4 * version`).
pub(crate) fn symbol_size(version: u8) -> u8 {
    debug_assert!((1..=40).contains(&version));
    17 + 4 * version
}

/// A borrowed, packed 1-bit region of a rendered raster.
///
/// Bits are MSB-first per row (`1` = black dot), matching
/// [`reyin_model::raster::RasterBand`]. Rows are `stride` bytes long and `data` must hold
/// at least `stride * height` bytes.
#[derive(Clone, Copy, Debug)]
pub struct RasterRegion<'a> {
    /// Width in dots.
    pub width: Dots,
    /// Height in dots.
    pub height: Dots,
    /// Bytes per row.
    pub stride: usize,
    /// Packed rows, at least `stride * height` bytes.
    pub data: &'a [u8],
}

impl<'a> RasterRegion<'a> {
    /// Validate the region geometry.
    pub fn validate(&self) -> Result<(), reyin_model::Error> {
        let rows = usize::try_from(self.height.0).unwrap_or(usize::MAX);
        let needed = rows.saturating_mul(self.stride);
        if usize::try_from(self.width.0).unwrap_or(usize::MAX) > self.stride.saturating_mul(8) {
            return Err(reyin_model::Error::new(
                reyin_model::ErrorCode::EInvalidDocument,
                "raster region width exceeds stride",
            ));
        }
        if self.data.len() < needed {
            return Err(reyin_model::Error::new(
                reyin_model::ErrorCode::EInvalidDocument,
                "raster region data shorter than stride * height",
            ));
        }
        Ok(())
    }

    /// Row `y` (0-based), `stride` bytes long, or `None` if out of range.
    fn row(&self, y: u32) -> Option<&'a [u8]> {
        if y >= self.height.0 {
            return None;
        }
        let start = (y as usize).checked_mul(self.stride)?;
        self.data.get(start..start.checked_add(self.stride)?)
    }

    /// Whether dot `x` of row `y` is black. Out-of-range dots are white.
    pub fn dot(&self, x: u32, y: u32) -> bool {
        if x >= self.width.0 {
            return false;
        }
        self.row(y)
            .and_then(|r| r.get((x / 8) as usize))
            .is_some_and(|b| b & (0x80 >> (x % 8)) != 0)
    }
}

/// Alignment-pattern centre coordinates for a version.
///
/// Same closed-form computation as the encoder (ISO/IEC 18004 Annex E positions are
/// defined by this recurrence), ported from `qrcodegen` (MIT, nayuki).
pub(crate) fn alignment_positions(version: u8) -> Vec<i32> {
    let ver = i32::from(version);
    if ver == 1 {
        return Vec::new();
    }
    let numalign = ver / 7 + 2;
    let step = if ver == 32 {
        26
    } else {
        (ver * 4 + numalign * 2 + 1) / (numalign * 2 - 2) * 2
    };
    let size = i32::from(symbol_size(version));
    let mut result: Vec<i32> = (0..numalign - 1).map(|i| size - 7 - i * step).collect();
    result.push(6);
    result.reverse();
    result
}

/// Marks every function-pattern module (finder + separator, timing, alignment, format
/// and version information, dark module). Geometry ported from `qrcodegen`'s
/// `draw_function_patterns` (MIT, nayuki), which follows ISO/IEC 18004 section 7.
pub(crate) fn function_map(version: u8) -> Vec<bool> {
    let size = i32::from(symbol_size(version));
    let mut map = vec![false; (size * size) as usize];
    let set = |x: i32, y: i32, map: &mut [bool]| {
        if (0..size).contains(&x) && (0..size).contains(&y) {
            map[(y * size + x) as usize] = true;
        }
    };

    // Timing patterns.
    for i in 0..size {
        set(6, i, &mut map);
        set(i, 6, &mut map);
    }

    // Finder patterns with their separator ring. Every module in the 9x9 around the
    // finder centre is a function module; only the colour depends on the distance
    // (this mirrors `qrcodegen`'s draw_finder_pattern, where the dist condition is
    // the module colour, not a marking guard).
    for (cx, cy) in [(3, 3), (size - 4, 3), (3, size - 4)] {
        for dy in -4i32..=4 {
            for dx in -4i32..=4 {
                set(cx + dx, cy + dy, &mut map);
            }
        }
    }

    // Alignment patterns (skip the three corners occupied by finders).
    let pos = alignment_positions(version);
    let numalign = pos.len();
    for (i, &px) in pos.iter().enumerate() {
        for (j, &py) in pos.iter().enumerate() {
            if i == 0 && j == 0 || i == 0 && j == numalign - 1 || i == numalign - 1 && j == 0 {
                continue;
            }
            for dy in -2..=2 {
                for dx in -2..=2 {
                    set(px + dx, py + dy, &mut map);
                }
            }
        }
    }

    // Format information, first copy (the (6,8)/(8,6) modules are timing, already set).
    for i in 0..6 {
        set(8, i, &mut map);
    }
    set(8, 7, &mut map);
    set(8, 8, &mut map);
    set(7, 8, &mut map);
    for i in 9..15 {
        set(14 - i, 8, &mut map);
    }
    // Format information, second copy, plus the always-dark module.
    for i in 0..8 {
        set(size - 1 - i, 8, &mut map);
    }
    for i in 8..15 {
        set(8, size - 15 + i, &mut map);
    }
    set(8, size - 8, &mut map);

    // Version information (versions 7 and up).
    if version >= 7 {
        for i in 0..18 {
            let a = size - 11 + i % 3;
            let b = i / 3;
            set(a, b, &mut map);
            set(b, a, &mut map);
        }
    }

    map
}

/// Number of data modules (function patterns excluded) for a version.
///
/// Closed form from the encoder (which cites ISO/IEC 18004); includes the remainder
/// bits, so it need not be a multiple of 8. Known anchors: v1 = 208 (26 codewords),
/// v2 = 352 (44), v10 = 2768 (346), v40 = 29648 (3706).
pub(crate) fn data_module_count(version: u8) -> u32 {
    let ver = u32::from(version);
    let mut result = (16 * ver + 128) * ver + 64;
    if ver >= 2 {
        let numalign = ver / 7 + 2;
        result -= (25 * numalign - 10) * numalign - 55;
        if ver >= 7 {
            result -= 36;
        }
    }
    debug_assert_eq!(
        result,
        function_map(version).iter().filter(|&&m| !m).count() as u32,
        "closed form and drawn function map disagree"
    );
    result
}

/// Render a symbol into an 8-bit luma buffer (0 = black, 255 = white) with a
/// `quiet`-module quiet zone and `module_px` dots per module. Internal renderer used by
/// the PNG export, verification tests and the property tests.
pub(crate) fn rasterize_luma(matrix: &QrMatrix, module_px: u32, quiet: u32) -> (u32, u32, Vec<u8>) {
    let size = u32::from(matrix.size());
    let out = size + 2 * quiet;
    let width = out * module_px;
    let mut buf = vec![255u8; (width * width) as usize];
    for my in 0..size {
        for mx in 0..size {
            if !matrix.module(mx, my) {
                continue;
            }
            for dy in 0..module_px {
                for dx in 0..module_px {
                    let x = (mx + quiet) * module_px + dx;
                    let y = (my + quiet) * module_px + dy;
                    buf[(y * width + x) as usize] = 0;
                }
            }
        }
    }
    (width, width, buf)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn symbol_sizes() {
        assert_eq!(symbol_size(1), 21);
        assert_eq!(symbol_size(10), 57);
        assert_eq!(symbol_size(40), 177);
    }

    #[test]
    fn alignment_positions_match_encoder() {
        // Anchors from ISO/IEC 18004 Annex E.
        assert_eq!(alignment_positions(2), vec![6, 18]);
        assert_eq!(alignment_positions(7), vec![6, 22, 38]);
        assert_eq!(alignment_positions(32), vec![6, 34, 60, 86, 112, 138]);
        // Any version's positions are symmetric, include 6, and stay in bounds.
        for v in 2..=40u8 {
            let pos = alignment_positions(v);
            let size = i32::from(symbol_size(v));
            assert!(pos.windows(2).all(|w| w[0] < w[1]));
            assert_eq!(pos[0], 6);
            assert!(pos.iter().all(|&p| (0..size).contains(&p)));
        }
    }

    /// Data-module counts against the closed form and the published total-codeword
    /// table (ISO/IEC 18004): v1 = 26 codewords (208 modules, 0 remainder bits),
    /// v2 = 44 (359 modules, 7 remainder), v3 = 70 (567, 7 remainder),
    /// v10 = 346 (2768, 0), v40 = 3706 (29648, 0).
    #[test]
    fn data_module_count_anchors() {
        assert_eq!(data_module_count(1), 208);
        assert_eq!(data_module_count(2), 359);
        assert_eq!(data_module_count(3), 567);
        assert_eq!(data_module_count(10), 2768);
        assert_eq!(data_module_count(1) / 8, 26);
        assert_eq!(data_module_count(2) / 8, 44);
        assert_eq!(data_module_count(3) / 8, 70);
        assert_eq!(data_module_count(10) / 8, 346);
        assert_eq!(data_module_count(40) / 8, 3706);
    }

    #[test]
    fn function_map_excludes_only_function_modules() {
        // v1: 441 total, 208 data -> 233 function modules.
        assert_eq!(function_map(1).iter().filter(|&&m| m).count(), 441 - 208);
        let map = function_map(2);
        let size = i32::from(symbol_size(2));
        // Finder core and separator (incl. its corner) are function modules.
        assert!(map[(5 * size + 5) as usize]);
        assert!(map[(7 * size + 7) as usize]);
        // Modules just outside the finder (except format info at row/col 8) are data.
        assert!(!map[(9 * size + 9) as usize]);
        assert!(!map[(12 * size + 12) as usize]);
        // Alignment pattern centre for version 2 is at (18, 18).
        assert!(map[(18 * size + 18) as usize]);
        // Timing row is function.
        assert!(map[(6 * size + 12) as usize]);
    }

    #[test]
    fn function_map_matches_closed_form_all_versions() {
        for v in 1..=40u8 {
            let size = i32::from(symbol_size(v));
            let function = function_map(v).iter().filter(|&&m| m).count() as u32;
            assert_eq!(
                size as u32 * size as u32 - function,
                data_module_count(v),
                "v{v}: drawn map and closed form disagree"
            );
        }
    }

    #[test]
    fn rasterize_has_quiet_zone() {
        let matrix = QrMatrix::from_modules(1, vec![true; 21 * 21]);
        let (w, h, buf) = rasterize_luma(&matrix, 2, 4);
        assert_eq!(w, h);
        assert_eq!(w, (21 + 8) * 2);
        // Corner of the quiet zone is white; the symbol centre is black.
        assert_eq!(buf[0], 255);
        assert_eq!(buf[((w / 2) * w + w / 2) as usize], 0);
    }

    #[test]
    fn raster_region_dot_and_bounds() {
        // 3x2 region, one black dot at (0,0) and one at (9,1).
        // Stride 5: row 1 starts at byte 5; x=9 is byte 1 of the row (0x40 = bit 1).
        let data = [0b1000_0000u8, 0, 0, 0, 0, 0, 0b0100_0000, 0, 0, 0];
        let region = RasterRegion {
            width: Dots(16),
            height: Dots(2),
            stride: 5,
            data: &data,
        };
        region.validate().unwrap();
        assert!(region.dot(0, 0));
        assert!(!region.dot(1, 0));
        assert!(region.dot(9, 1));
        // Out of range is white.
        assert!(!region.dot(16, 0));
        assert!(!region.dot(0, 2));
        assert!(!region.dot(1, 1));
    }

    #[test]
    fn raster_region_validation() {
        let data = [0u8; 4];
        let region = RasterRegion {
            width: Dots(16),
            height: Dots(2),
            stride: 5,
            data: &data,
        };
        assert!(region.validate().is_err()); // too short
    }
}
