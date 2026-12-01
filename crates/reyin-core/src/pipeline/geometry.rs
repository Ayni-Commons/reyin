//! Page geometry: how a source page maps onto the device's printable area.
//!
//! Every value here is computed with checked arithmetic and validated before
//! the pipeline emits a single band (geometry is validated
//! against the open page *before* any write, with a typed reject rather than
//! a clamp).

#[cfg(any(feature = "formats", feature = "pdf", test))]
use reyin_model::options::Scaling;
use reyin_model::units::Dpi;
use reyin_model::units::Um;
use reyin_model::{Error, ErrorCode};

use crate::error;

/// Hard cap on page area in dots (mirrors the option-resolution cap so a job
/// that passed `PrintOptions::resolve` also passes here).
pub(crate) const MAX_PAGE_DOTS: u128 = 100_000_000;

/// The printable raster size of one page.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct PageSpec {
    /// Printable width in dots, bounded by the print head.
    pub(crate) width: u32,
    /// Page length in dots.
    pub(crate) length: u32,
    /// Resolution.
    pub(crate) dpi: Dpi,
}

impl PageSpec {
    /// Validate the spec itself (called before `begin_page`).
    pub(crate) fn validate(&self) -> Result<(), Error> {
        if self.width == 0 || self.length == 0 {
            return Err(error::invalid(format!(
                "page dimensions {}x{} must be positive",
                self.width, self.length
            )));
        }
        let area = u128::from(self.width) * u128::from(self.length);
        if area > MAX_PAGE_DOTS {
            return Err(error::too_large(format!(
                "page area {area} dots exceeds {MAX_PAGE_DOTS}"
            )));
        }
        if self.dpi.x == 0 || self.dpi.y == 0 {
            return Err(Error::new(
                ErrorCode::EUnsupportedOption,
                "printer reports a zero resolution",
            ));
        }
        Ok(())
    }

    /// Validate one band against this page before it is encoded or written.
    pub(crate) fn check_band(&self, y: u32, rows: u32, width: u32) -> Result<(), Error> {
        if rows == 0 {
            return Err(error::invalid("band has zero rows"));
        }
        if width > self.width {
            return Err(error::invalid(format!(
                "band width {width} exceeds the page width {}",
                self.width
            )));
        }
        let bottom = y.checked_add(rows).ok_or_else(|| {
            error::invalid(format!(
                "band at y {y} with {rows} rows overflows the coordinate space"
            ))
        })?;
        if bottom > self.length {
            return Err(error::invalid(format!(
                "band at y {y} with {rows} rows extends past the page length {}",
                self.length
            )));
        }
        Ok(())
    }
}

/// The printable width in dots: the stock width capped by the print head.
pub(crate) fn printable_width(stock: Um, dpi_x: u16, head_dots: u32) -> Result<u32, Error> {
    let dots = stock.to_dots(dpi_x).0;
    let width = dots.min(head_dots);
    if width == 0 {
        return Err(error::invalid(format!(
            "media width {} um is 0 dots at {dpi_x} dpi",
            stock.0
        )));
    }
    Ok(width)
}

/// The length of a fixed-length label in dots.
#[cfg(any(feature = "formats", feature = "pdf"))]
pub(crate) fn fixed_length(length: Um, dpi_y: u16) -> Result<u32, Error> {
    let dots = length.to_dots(dpi_y).0;
    if dots == 0 {
        return Err(error::invalid(format!(
            "media length {} um is 0 dots at {dpi_y} dpi",
            length.0
        )));
    }
    Ok(dots)
}

/// The length of a page on continuous media derived from image content:
/// `Fit`/`Fill` fit the content to the roll width (keeping the aspect ratio),
/// `None` keeps the content's own physical height, and the downscale-only
/// `Auto` keeps the content's height when it already fits and fits the width
/// otherwise.
#[cfg(any(feature = "formats", feature = "pdf", test))]
pub(crate) fn continuous_length(
    content_px: (u32, u32),
    content_dpi: Dpi,
    width_dots: u32,
    target_dpi: Dpi,
    scaling: Scaling,
) -> Result<u32, Error> {
    let (w_px, h_px) = content_px;
    if w_px == 0 || h_px == 0 {
        return Err(error::invalid("continuous media needs content with a size"));
    }
    if content_dpi.x == 0 || content_dpi.y == 0 {
        return Err(Error::new(
            ErrorCode::EUnsupportedOption,
            "document claims a zero resolution",
        ));
    }
    // Content size at the target resolution, in dots.
    let ew = f64::from(w_px) * f64::from(target_dpi.x) / f64::from(content_dpi.x);
    let eh = f64::from(h_px) * f64::from(target_dpi.y) / f64::from(content_dpi.y);
    let length = match scaling {
        Scaling::None => eh,
        // Auto is downscale-only: content that already fits the roll keeps its
        // own height instead of being fitted (and enlarged) to the roll width.
        Scaling::Auto => {
            if ew <= 0.0 {
                return Err(error::invalid("content width is zero at the target dpi"));
            }
            eh.min(eh * (f64::from(width_dots) / ew))
        }
        Scaling::Fit | Scaling::Fill => {
            if ew <= 0.0 {
                return Err(error::invalid("content width is zero at the target dpi"));
            }
            eh * (f64::from(width_dots) / ew)
        }
    };
    if !length.is_finite() || length <= 0.0 {
        return Err(error::invalid("derived page length is not positive"));
    }
    // `as u32` saturates; reject absurd pages explicitly.
    if length >= f64::from(u32::MAX) {
        return Err(error::too_large("derived page length overflows"));
    }
    Ok(length.round().max(1.0) as u32)
}

/// Total labels for a job, or `None` when the page count is not known until
/// the document streams. Checked: a hostile pages×copies product is rejected,
/// never truncated.
pub(crate) fn labels_total(pages: Option<u32>, copies: u32) -> Option<u32> {
    pages.and_then(|p| {
        u64::from(p)
            .checked_mul(u64::from(copies))
            .and_then(|n| u32::try_from(n).ok())
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn page_spec_rejects_zero_and_huge() {
        let dpi = Dpi::square(203);
        assert!(
            PageSpec {
                width: 0,
                length: 10,
                dpi
            }
            .validate()
            .is_err()
        );
        assert!(
            PageSpec {
                width: 10,
                length: 0,
                dpi
            }
            .validate()
            .is_err()
        );
        assert!(
            PageSpec {
                width: 10_000,
                length: 20_000,
                dpi
            }
            .validate()
            .is_err()
        );
        assert!(
            PageSpec {
                width: 10,
                length: 20,
                dpi: Dpi::square(0)
            }
            .validate()
            .is_err()
        );
        assert!(
            PageSpec {
                width: 832,
                length: 2000,
                dpi
            }
            .validate()
            .is_ok()
        );
    }

    #[test]
    fn bands_are_validated_against_the_page() {
        let spec = PageSpec {
            width: 100,
            length: 50,
            dpi: Dpi::square(203),
        };
        assert!(spec.check_band(0, 1, 100).is_ok());
        assert!(spec.check_band(49, 1, 100).is_ok());
        assert!(spec.check_band(0, 1, 101).is_err(), "wider than the page");
        assert!(spec.check_band(50, 1, 100).is_err(), "past the end");
        assert!(spec.check_band(49, 2, 100).is_err(), "overruns");
        assert!(spec.check_band(0, 0, 100).is_err(), "empty band");
        let overflow = spec.check_band(u32::MAX - 1, 4, 100);
        assert!(overflow.is_err(), "checked addition, not a wrap");
    }

    #[test]
    fn width_is_capped_by_the_head() {
        assert_eq!(printable_width(Um::from_mm(150), 203, 832).unwrap(), 832);
        assert_eq!(
            printable_width(Um::from_mm(50), 203, 832).unwrap(),
            Um::from_mm(50).to_dots(203).0
        );
        assert!(
            printable_width(Um(1), 1, 832).is_err(),
            "sub-dot widths are rejected"
        );
    }

    #[test]
    fn continuous_length_preserves_aspect() {
        // 400x200 px at 203 dpi: fit to a 800-dot width doubles the height.
        let len = continuous_length(
            (400, 200),
            Dpi::square(203),
            800,
            Dpi::square(203),
            Scaling::Fit,
        )
        .unwrap();
        assert_eq!(len, 400);
        // 1:1 keeps the content's own height in dots.
        let len = continuous_length(
            (400, 200),
            Dpi::square(203),
            800,
            Dpi::square(203),
            Scaling::None,
        )
        .unwrap();
        assert_eq!(len, 200);
        // Auto is downscale-only: content narrower than the roll keeps its own
        // height (no enlargement, no blank tail).
        let len = continuous_length(
            (400, 200),
            Dpi::square(203),
            800,
            Dpi::square(203),
            Scaling::Auto,
        )
        .unwrap();
        assert_eq!(len, 200);
        // Content wider than the roll is fitted to the width.
        let len = continuous_length(
            (400, 200),
            Dpi::square(203),
            200,
            Dpi::square(203),
            Scaling::Auto,
        )
        .unwrap();
        assert_eq!(len, 100);
        // Higher-resolution content: 800×400 px at 406 dpi is 400×200 dots
        // at 203 dpi; fitting a 400-dot-wide page scales by exactly 1.
        let len = continuous_length(
            (800, 400),
            Dpi::square(406),
            400,
            Dpi::square(203),
            Scaling::Fit,
        )
        .unwrap();
        assert_eq!(len, 200);
        // Half-width page: scale 0.5 → length 100.
        let len = continuous_length(
            (800, 400),
            Dpi::square(406),
            200,
            Dpi::square(203),
            Scaling::Fit,
        )
        .unwrap();
        assert_eq!(len, 100);
        assert!(
            continuous_length(
                (0, 10),
                Dpi::square(203),
                100,
                Dpi::square(203),
                Scaling::Fit
            )
            .is_err()
        );
        assert!(
            continuous_length(
                (10, 10),
                Dpi::square(0),
                100,
                Dpi::square(203),
                Scaling::Fit
            )
            .is_err()
        );
    }

    #[test]
    fn labels_total_checks_multiplication() {
        assert_eq!(labels_total(Some(3), 2), Some(6));
        assert_eq!(labels_total(None, 2), None);
        assert_eq!(labels_total(Some(u32::MAX), 2), None, "overflow rejected");
        assert_eq!(labels_total(Some(2), 0), Some(0));
    }
}
