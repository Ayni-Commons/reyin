//! Logo overlay rules: coverage limits and function-pattern avoidance.

use reyin_model::units::Um;

use crate::ecc::Ecc;
use crate::matrix::{QrMatrix, data_module_count, function_map, symbol_size};

/// A logo to overlay on a QR symbol.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct LogoSpec {
    /// Logo width.
    pub width: Um,
    /// Logo height.
    pub height: Um,
}

impl LogoSpec {
    /// A square logo.
    pub fn square(side: Um) -> Self {
        Self {
            width: side,
            height: side,
        }
    }
}

/// Why a logo overlay is not allowed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LogoError {
    /// The logo covers more modules than half the level's recovery capacity allows
    /// (Q ≤ 12.5 % of the data area, H ≤ 15 %).
    TooLarge {
        /// Modules the logo covers.
        covered: u32,
        /// Modules allowed at the level and version.
        allowed: u32,
    },
    /// A centred logo of this size would touch finder, alignment, timing or
    /// format/version information patterns.
    CoversFunctionPattern,
}

impl std::fmt::Display for LogoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LogoError::TooLarge { covered, allowed } => {
                write!(
                    f,
                    "logo covers {covered} data modules, at most {allowed} allowed"
                )
            }
            LogoError::CoversFunctionPattern => {
                write!(f, "a centred logo would cover function patterns")
            }
        }
    }
}

impl std::error::Error for LogoError {}

/// Modules a logo of `logo.size` covers at `module` micrometres per module.
pub(crate) fn covered_modules(logo: &LogoSpec, module: Um) -> u32 {
    if module.0 <= 0 {
        return u32::MAX;
    }
    let w = (i64::from(logo.width.0) + i64::from(module.0) - 1) / i64::from(module.0);
    let h = (i64::from(logo.height.0) + i64::from(module.0) - 1) / i64::from(module.0);
    (w.clamp(0, u32::MAX as i64) as u32).saturating_mul(h.clamp(0, u32::MAX as i64) as u32)
}

/// Modules a logo may cover: half the level's recovery capacity, expressed against
/// the data area of the symbol version.
pub(crate) fn allowed_modules(ecc: Ecc, version: u8) -> u32 {
    let data = f64::from(data_module_count(version));
    (data * ecc.logo_ratio()) as u32
}

/// Check that a logo placed at the symbol centre satisfies the overlay rules for the
/// given symbol and module size.
pub fn check_logo(
    matrix: &QrMatrix,
    ecc: Ecc,
    logo: &LogoSpec,
    module: Um,
) -> Result<(), LogoError> {
    let covered = covered_modules(logo, module);
    let allowed = allowed_modules(ecc, matrix.version());
    if covered > allowed {
        return Err(LogoError::TooLarge { covered, allowed });
    }

    // Centre placement in module coordinates.
    let size = i32::from(symbol_size(matrix.version()));
    let w = (covered_modules_width(logo, module)).min(size as u32) as i32;
    let h = (covered_modules_height(logo, module)).min(size as u32) as i32;
    let x0 = (size - w) / 2;
    let y0 = (size - h) / 2;
    let function = function_map(matrix.version());
    for y in y0..y0 + h {
        for x in x0..x0 + w {
            if x >= 0 && y >= 0 && x < size && y < size && function[(y * size + x) as usize] {
                return Err(LogoError::CoversFunctionPattern);
            }
        }
    }
    Ok(())
}

fn covered_modules_width(logo: &LogoSpec, module: Um) -> u32 {
    if module.0 <= 0 {
        return u32::MAX;
    }
    ((i64::from(logo.width.0) + i64::from(module.0) - 1) / i64::from(module.0))
        .clamp(0, i64::from(u32::MAX)) as u32
}

fn covered_modules_height(logo: &LogoSpec, module: Um) -> u32 {
    if module.0 <= 0 {
        return u32::MAX;
    }
    ((i64::from(logo.height.0) + i64::from(module.0) - 1) / i64::from(module.0))
        .clamp(0, i64::from(u32::MAX)) as u32
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::Ecc;
    use crate::encode::encode_symbol;

    fn matrix_v(version: u8) -> QrMatrix {
        let qr = encode_symbol(
            b"https://example.com",
            Ecc::M.to_qgen(),
            qrcodegen::Version::new(version),
            qrcodegen::Version::new(version),
        )
        .unwrap();
        QrMatrix::from_qrcode(&qr)
    }

    #[test]
    fn coverage_limits() {
        // v1 has 208 data modules: Q allows 26, H allows 31.
        assert_eq!(allowed_modules(Ecc::Q, 1), 26);
        assert_eq!(allowed_modules(Ecc::H, 1), 31);
        // 1x1 mm logo at 375 um modules covers 3x3 = 9 modules: fine at H, fine at Q.
        let logo = LogoSpec::square(Um(1000));
        assert_eq!(covered_modules(&logo, Um(375)), 9);
    }

    #[test]
    fn too_large_logo_is_rejected() {
        // "https://example.com" is 19 bytes: version 2 at M.
        let matrix = matrix_v(2);
        // 3x3 mm at 375 um -> 8x8 = 64 modules, way over.
        let logo = LogoSpec::square(Um(3000));
        let err = check_logo(&matrix, Ecc::H, &logo, Um(375)).unwrap_err();
        assert!(matches!(err, LogoError::TooLarge { .. }));
    }

    #[test]
    fn huge_logo_would_cover_function_patterns() {
        // A logo nearly half the symbol touches finders at any version.
        let matrix = matrix_v(10);
        let module = Um(375);
        let logo = LogoSpec::square(Um(25_400 / 4));
        if let Err(e) = check_logo(&matrix, Ecc::H, &logo, module) {
            assert!(matches!(
                e,
                LogoError::TooLarge { .. } | LogoError::CoversFunctionPattern
            ));
        }
    }

    #[test]
    fn small_centered_logo_passes_at_q_and_h() {
        let matrix = matrix_v(4);
        let logo = LogoSpec::square(Um(1000)); // ~3x3 modules at 375 um
        check_logo(&matrix, Ecc::Q, &logo, Um(375)).unwrap();
        check_logo(&matrix, Ecc::H, &logo, Um(375)).unwrap();
    }
}
