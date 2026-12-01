//! Shared helpers for the reyin-pdf integration tests.

#![allow(dead_code)]

use reyin_model::media::MediaSize;
use reyin_model::options::{
    Dither, LabelMode, MediaTracking, PrintMethod, ResolvedOptions, Roll, Scaling,
};
use reyin_model::raster::PageSetup;
use reyin_model::units::{Dots, Dpi, Um};

/// A `PageSetup` for `width_mm` × `length_mm` (or continuous) media at `dpi`.
pub fn page_setup(width_mm: i32, length_mm: Option<i32>, dpi: u16) -> PageSetup {
    let dots_per_mm = f64::from(dpi) / 25.4;
    PageSetup {
        index: 0,
        width: Dots((f64::from(width_mm) * dots_per_mm).round() as u32),
        length: Dots(length_mm.map_or(1200, |l| (f64::from(l) * dots_per_mm).round() as u32)),
        dpi: Dpi::square(dpi),
        options: resolved(width_mm, length_mm, Dpi::square(dpi)),
        last: true,
    }
}

/// A `PageSetup` sized exactly in inches (no millimetre rounding), so a
/// matching PDF page prints truly 1:1.
pub fn page_setup_in(width_in: f64, length_in: f64, dpi: u16) -> PageSetup {
    let to_dots = |inch: f64| (inch * f64::from(dpi)).round() as u32;
    let mm = |inch: f64| Um((inch * 25_400.0).round() as i32);
    let mut options = resolved(0, None, Dpi::square(dpi));
    options.media_size = MediaSize {
        width: mm(width_in),
        length: Some(mm(length_in)),
    };
    PageSetup {
        index: 0,
        width: Dots(to_dots(width_in)),
        length: Dots(to_dots(length_in)),
        dpi: Dpi::square(dpi),
        options,
        last: true,
    }
}

fn resolved(width_mm: i32, length_mm: Option<i32>, dpi: Dpi) -> ResolvedOptions {
    ResolvedOptions {
        label_mode: LabelMode::TearOff,
        tear_offset: Um(0),
        media_tracking: MediaTracking::Continuous,
        media_top_offset: Um(0),
        media_left_offset: Um(0),
        darkness_pct: 50,
        resolution: dpi,
        roll: Roll::Main,
        speed_ips_x10: 0,
        media_size: MediaSize {
            width: Um::from_mm(width_mm),
            length: length_mm.map(Um::from_mm),
        },
        print_method: PrintMethod::DirectThermal,
        copies: 1,
        cut_every: None,
        dither: Dither::Ordered,
        scaling: Scaling::Fit,
        orientation: reyin_model::geometry::Rotation::R0,
    }
}

/// Collect a whole `GraySource` page into a dense `width × height` buffer.
/// Returns `(width, height, gray)`.
pub fn collect_page(
    src: &mut dyn reyin_formats::GraySource,
) -> Result<(u32, u32, Vec<u8>), reyin_model::Error> {
    let page = src
        .next_page()?
        .ok_or_else(|| reyin_model::Error::new(reyin_model::ErrorCode::EInternal, "no page"))?;
    let mut gray = Vec::new();
    let mut buf = Vec::new();
    while let Some(band) = src.next_band(256, &mut buf)? {
        for r in 0..band.rows as usize {
            let start = r * band.stride;
            gray.extend_from_slice(&buf[start..start + band.width as usize]);
        }
    }
    Ok((page.width_px, page.height_px, gray))
}
