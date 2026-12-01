//! Fitting: scale, rotate and offset a greyscale page onto a target page.

use fast_image_resize::images::Image;
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};
use reyin_model::{
    Error,
    geometry::Rotation,
    raster::{GrayBand, PageSetup},
    units::{Dpi, Um},
};

use crate::source::{GraySource, SourcePage};

/// How source content is scaled to the target.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Scaling {
    /// 1:1 at device DPI, centred, cropped.
    None,
    /// Scale to fit inside, preserving aspect ratio.
    #[default]
    Fit,
    /// Scale to cover, cropping overflow.
    Fill,
    /// `None` when the source already fits, otherwise `Fit`: downscale only,
    /// never enlarges.
    Auto,
}

/// Fit a source page onto a target page.
pub struct Fitter {
    src: SourcePage,
    target: PageSetup,
    scaling: Scaling,
    rotation: Rotation,
    /// Working buffer for the output band passed to `sink`.
    buffer: Vec<u8>,
}

impl Fitter {
    /// Create a fitter for a source page and target setup.
    pub fn new(src: SourcePage, target: &PageSetup, scaling: Scaling, rotation: Rotation) -> Self {
        Self {
            src,
            target: target.clone(),
            scaling,
            rotation,
            buffer: Vec::new(),
        }
    }

    /// Sanity bound for DPI claims from untrusted files.
    const MAX_SOURCE_DPI: u16 = 4800;

    /// Use the claimed source DPI when it is plausible, else assume 203.
    fn sane_dpi(dpi: Dpi) -> Dpi {
        let ok = |v: u16| (1..=Self::MAX_SOURCE_DPI).contains(&v);
        if ok(dpi.x) && ok(dpi.y) {
            dpi
        } else {
            Dpi::square(203)
        }
    }

    /// Convert a media offset in micrometres to device dots.
    fn um_to_dots(um: Um, dpi: u16) -> i64 {
        i64::from(um.0) * i64::from(dpi) / 25_400
    }

    /// Process the source into bands, calling `sink` for each output band.
    pub fn process(
        &mut self,
        src: &mut dyn GraySource,
        sink: &mut dyn FnMut(GrayBand<'_>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if matches!(self.scaling, Scaling::None) && matches!(self.rotation, Rotation::R0) {
            return self.process_none(src, sink);
        }
        self.process_scaled(src, sink)
    }

    /// Buffered path: decode the whole page, rotate, scale and emit bands.
    fn process_scaled(
        &mut self,
        src: &mut dyn GraySource,
        sink: &mut dyn FnMut(GrayBand<'_>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let page_w = self.src.width_px as usize;
        let page_h = self.src.height_px as usize;
        let mut page = vec![255u8; page_w * page_h];
        let mut src_buf = Vec::new();
        while let Some(band) = src.next_band(128, &mut src_buf)? {
            for r in 0..band.rows as usize {
                let y = band.y as usize + r;
                if y >= page_h {
                    break;
                }
                let n = (band.width as usize).min(page_w);
                let dst_off = y * page_w;
                let src_off = r * band.stride;
                page[dst_off..dst_off + n].copy_from_slice(&src_buf[src_off..src_off + n]);
            }
        }
        let (page, page_w, page_h) = rotate(page, page_w, page_h, self.rotation);

        let out_w = self.target.width.0 as usize;
        let out_h = self.target.length.0 as usize;
        // Source size at the target DPI (1:1 means equal physical size).
        let src_dpi = Self::sane_dpi(self.src.dpi.unwrap_or(Dpi::square(203)));
        let resample_x = f64::from(self.target.dpi.x) / f64::from(src_dpi.x);
        let resample_y = f64::from(self.target.dpi.y) / f64::from(src_dpi.y);
        let eff_w = page_w as f64 * resample_x;
        let eff_h = page_h as f64 * resample_y;

        let factor = match self.scaling {
            Scaling::None => 1.0,
            Scaling::Fit => (out_w as f64 / eff_w).min(out_h as f64 / eff_h),
            Scaling::Fill => (out_w as f64 / eff_w).max(out_h as f64 / eff_h),
            Scaling::Auto => {
                // Downscale only: a page that already fits is printed at its own
                // size, never enlarged (PWG 5100.13 6.2.5 auto-fit; reyin-model
                // documents Auto the same way).
                if eff_w <= out_w as f64 && eff_h <= out_h as f64 {
                    1.0
                } else {
                    (out_w as f64 / eff_w).min(out_h as f64 / eff_h)
                }
            }
        };

        // Resample to target DPI, then apply the physical fit factor.
        let new_w = ((page_w as f64 * resample_x * factor).round() as usize).max(1);
        let new_h = ((page_h as f64 * resample_y * factor).round() as usize).max(1);
        // Backstop against absurd sizes from hostile DPI claims or extreme
        // aspect ratios with `Fill`: never allocate far beyond the target.
        let out_px = out_w as u64 * out_h as u64;
        let new_px = new_w as u64 * new_h as u64;
        if new_px > out_px.saturating_mul(16).max(16_777_216) {
            return Err(Error::new(
                reyin_model::ErrorCode::EDocumentTooLarge,
                "scaled page exceeds size limit",
            ));
        }
        let mut scaled = ScaledPage::new(page, page_w, page_h, new_w, new_h, factor)?;

        // Compose one target row at a time instead of allocating a second
        // full target canvas. Keep the same centering, offsets and crop math.
        self.buffer.resize(out_w, 255);
        let left = Self::um_to_dots(self.target.options.media_left_offset, self.target.dpi.x);
        let top = Self::um_to_dots(self.target.options.media_top_offset, self.target.dpi.y);
        let base_x = (out_w as i64 - new_w as i64) / 2 + left;
        let base_y = (out_h as i64 - new_h as i64) / 2 + top;
        let skip_x = (-base_x).max(0) as usize;
        let copy_w = new_w.min(out_w.saturating_sub(base_x.max(0) as usize));
        for y in 0..out_h {
            self.buffer.fill(255);
            let sy = y as i64 - base_y;
            if sy >= 0 && sy < new_h as i64 && copy_w > 0 && skip_x < new_w {
                let copy_w = copy_w.min(new_w - skip_x);
                let dst = base_x.max(0) as usize;
                let row = scaled.row(sy as usize)?;
                self.buffer[dst..dst + copy_w].copy_from_slice(&row[skip_x..skip_x + copy_w]);
            }
            sink(GrayBand {
                y: y as u32,
                rows: 1,
                width: self.target.width.0,
                stride: out_w,
                data: &self.buffer,
            })?;
        }
        Ok(())
    }

    fn process_none(
        &mut self,
        src: &mut dyn GraySource,
        sink: &mut dyn FnMut(GrayBand<'_>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        if !matches!(self.rotation, Rotation::R0) {
            return Err(Error::unsupported(
                "rotation other than 0° with Scaling::None",
            ));
        }
        let out_w = self.target.width.0;
        let out_h = self.target.length.0;
        // Centre the source 1:1 (one source pixel per device dot), shifted by
        // the media offsets.
        let left = Self::um_to_dots(self.target.options.media_left_offset, self.target.dpi.x);
        let top = Self::um_to_dots(self.target.options.media_top_offset, self.target.dpi.y);
        let offset_x = (out_w as i64 - i64::from(self.src.width_px)) / 2 + left;
        let offset_y = (out_h as i64 - i64::from(self.src.height_px)) / 2 + top;

        // Read source bands and emit output bands of the same row height.
        let mut src_buf = Vec::new();
        while let Some(band) = src.next_band(128, &mut src_buf)? {
            let y_start = band.y;
            let y_end = y_start + band.rows;
            for y in y_start..y_end {
                let mapped_y = y as i64 + offset_y;
                if mapped_y < 0 || mapped_y >= out_h as i64 {
                    continue;
                }
                self.buffer.resize(out_w as usize, 255);
                self.buffer.fill(255);
                let row_start = (y - y_start) as usize * band.stride;
                let src_row = &src_buf[row_start..row_start + band.width as usize];
                // Map source row into output row at 1:1 physical size.
                for (sx, &px) in src_row.iter().enumerate() {
                    let tx = sx as i64 + offset_x;
                    if tx >= 0 && tx < out_w as i64 {
                        self.buffer[tx as usize] = px;
                    }
                }
                let band = GrayBand {
                    y: mapped_y as u32,
                    rows: 1,
                    width: out_w,
                    stride: out_w as usize,
                    data: &self.buffer,
                };
                sink(band)?;
            }
        }
        Ok(())
    }
}

/// Rotate a greyscale buffer clockwise; returns (pixels, width, height).
fn rotate(page: Vec<u8>, w: usize, h: usize, rotation: Rotation) -> (Vec<u8>, usize, usize) {
    match rotation {
        Rotation::R0 => (page, w, h),
        Rotation::R90 => {
            let mut out = vec![0u8; page.len()];
            for y in 0..h {
                for x in 0..w {
                    out[x * h + (h - 1 - y)] = page[y * w + x];
                }
            }
            (out, h, w)
        }
        Rotation::R180 => {
            let mut out = vec![0u8; page.len()];
            for y in 0..h {
                for x in 0..w {
                    out[(h - 1 - y) * w + (w - 1 - x)] = page[y * w + x];
                }
            }
            (out, w, h)
        }
        Rotation::R270 => {
            let mut out = vec![0u8; page.len()];
            for y in 0..h {
                for x in 0..w {
                    out[(w - 1 - x) * h + y] = page[y * w + x];
                }
            }
            (out, h, w)
        }
    }
}

/// Scale a greyscale buffer: box filtering for integer factors, Lanczos-3
/// otherwise (per the crate spec).
/// Resample large images in globally aligned output bands. Keeping the source
/// image intact preserves filter support across band boundaries.
struct ScaledPage {
    pixels: Vec<u8>,
    source: Option<Image<'static>>,
    resizer: Resizer,
    width: usize,
    height: usize,
    band_start: usize,
    factor: f64,
}

impl ScaledPage {
    fn new(
        page: Vec<u8>,
        w: usize,
        h: usize,
        width: usize,
        height: usize,
        factor: f64,
    ) -> Result<Self, Error> {
        let (pixels, source) = if w == width && h == height {
            (page, None)
        } else if width.saturating_mul(height) <= 4 * 1024 * 1024 {
            (resize_gray(&page, w, h, width, height, factor)?, None)
        } else {
            let source =
                Image::from_vec_u8(w as u32, h as u32, page, PixelType::U8).map_err(|e| {
                    Error::new(reyin_model::ErrorCode::EInternal, format!("resize: {e}"))
                })?;
            (Vec::new(), Some(source))
        };
        Ok(Self {
            pixels,
            source,
            resizer: Resizer::new(),
            width,
            height,
            band_start: usize::MAX,
            factor,
        })
    }

    fn row(&mut self, y: usize) -> Result<&[u8], Error> {
        let Some(source) = &self.source else {
            return Ok(&self.pixels[y * self.width..(y + 1) * self.width]);
        };
        // Align bands to integral source-row periods. An arbitrary fractional
        // crop changes the resizer's quantized coefficient table and can alter
        // pixels, which is unacceptable for deterministic recovery.
        let mut a = source.height() as usize;
        let mut b = self.height;
        while b != 0 {
            (a, b) = (b, a % b);
        }
        let period = self.height / a;
        let rows_per_band = period * (128 / period).max(1);
        let start = y / rows_per_band * rows_per_band;
        if start != self.band_start {
            let end = (start + rows_per_band).min(self.height);
            let source_h = f64::from(source.height());
            let top = start as f64 * source_h / self.height as f64;
            let bottom = end as f64 * source_h / self.height as f64;
            let filter = if (self.factor - self.factor.round()).abs() < 1e-9 && self.factor >= 1.0 {
                FilterType::Box
            } else {
                FilterType::Lanczos3
            };
            let options = ResizeOptions::new()
                .resize_alg(ResizeAlg::Convolution(filter))
                .crop(0.0, top, f64::from(source.width()), bottom - top);
            let mut image = Image::new(self.width as u32, (end - start) as u32, PixelType::U8);
            self.resizer
                .resize(source, &mut image, &options)
                .map_err(|e| {
                    Error::new(reyin_model::ErrorCode::EInternal, format!("resize: {e}"))
                })?;
            self.pixels = image.into_vec();
            self.band_start = start;
        }
        let offset = (y - start) * self.width;
        Ok(&self.pixels[offset..offset + self.width])
    }
}

fn resize_gray(
    page: &[u8],
    w: usize,
    h: usize,
    new_w: usize,
    new_h: usize,
    factor: f64,
) -> Result<Vec<u8>, Error> {
    let filter = if (factor - factor.round()).abs() < 1e-9 && factor >= 1.0 {
        FilterType::Box
    } else {
        FilterType::Lanczos3
    };
    let src_img = Image::from_vec_u8(w as u32, h as u32, page.to_vec(), PixelType::U8)
        .map_err(|e| Error::new(reyin_model::ErrorCode::EInternal, format!("resize: {e}")))?;
    let mut dst_img = Image::new(new_w as u32, new_h as u32, PixelType::U8);
    let mut resizer = Resizer::new();
    let options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(filter));
    resizer
        .resize(&src_img, &mut dst_img, &options)
        .map_err(|e| Error::new(reyin_model::ErrorCode::EInternal, format!("resize: {e}")))?;
    Ok(dst_img.into_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::GrayBandInfo;
    use reyin_model::media::MediaSize;
    use reyin_model::options::{
        Dither as ResolvedDither, LabelMode, MediaTracking, PrintMethod, ResolvedOptions, Roll,
        Scaling as ResolvedScaling,
    };
    use reyin_model::units::{Dots, Um};

    fn page_setup(width: u32, length: u32, dpi: u16) -> PageSetup {
        PageSetup {
            index: 0,
            width: Dots(width),
            length: Dots(length),
            dpi: Dpi::square(dpi),
            options: ResolvedOptions {
                label_mode: LabelMode::TearOff,
                tear_offset: Um(0),
                media_tracking: MediaTracking::Continuous,
                media_top_offset: Um(0),
                media_left_offset: Um(0),
                darkness_pct: 50,
                resolution: Dpi::square(dpi),
                roll: Roll::Main,
                speed_ips_x10: 0,
                media_size: MediaSize {
                    width: Um::from_mm(100),
                    length: None,
                },
                print_method: PrintMethod::DirectThermal,
                copies: 1,
                cut_every: None,
                dither: ResolvedDither::Ordered,
                scaling: ResolvedScaling::None,
                orientation: Rotation::R0,
            },
            last: true,
        }
    }

    fn fake_source(width: u32, height: u32) -> impl GraySource {
        struct Fake {
            page: SourcePage,
            y: u32,
            done: bool,
        }
        impl GraySource for Fake {
            fn next_page(&mut self) -> Result<Option<SourcePage>, Error> {
                if self.done {
                    return Ok(None);
                }
                self.done = true;
                Ok(Some(self.page))
            }
            fn next_band(
                &mut self,
                max_rows: u32,
                buf: &mut Vec<u8>,
            ) -> Result<Option<GrayBandInfo>, Error> {
                if self.y >= self.page.height_px {
                    return Ok(None);
                }
                let rows = max_rows.min(self.page.height_px - self.y).max(1);
                buf.clear();
                buf.resize(rows as usize * self.page.width_px as usize, 0);
                let info = GrayBandInfo {
                    y: self.y,
                    rows,
                    width: self.page.width_px,
                    stride: self.page.width_px as usize,
                };
                self.y += rows;
                Ok(Some(info))
            }
        }
        Fake {
            page: SourcePage {
                width_px: width,
                height_px: height,
                dpi: Some(Dpi::square(203)),
                index: 1,
            },
            y: 0,
            done: false,
        }
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn none_centres_and_crops() {
        let src = SourcePage {
            width_px: 4,
            height_px: 4,
            dpi: Some(Dpi::square(203)),
            index: 1,
        };
        let target = page_setup(6, 6, 203);
        let mut fitter = Fitter::new(src, &target, Scaling::None, Rotation::R0);
        let mut bands = Vec::new();
        let mut sink = |band: GrayBand<'_>| {
            bands.push((band.y, band.rows, band.width, band.data.to_vec()));
            Ok(())
        };
        let mut source = fake_source(4, 4);
        fitter.process(&mut source, &mut sink).unwrap();
        assert_eq!(bands.len(), 4);
        assert_eq!(bands[0].0, 1); // offset_y = (6-4)/2
        assert_eq!(bands[0].2, 6);
        // Row should be white, then 4 zeros, then white.
        assert_eq!(bands[0].3, vec![255, 0, 0, 0, 0, 255]);
    }

    #[test]
    fn rotate_r90_swaps_axes() {
        // 2 wide x 3 high: values are y * 2 + x.
        let page: Vec<u8> = (0..6).collect();
        let (out, w, h) = rotate(page, 2, 3, Rotation::R90);
        assert_eq!((w, h), (3, 2));
        // (0,0) -> (2,0); (1,0) -> (2,1); (0,1) -> (1,0); (0,2) -> (0,0).
        assert_eq!(out[2], 0);
        assert_eq!(out[5], 1);
        assert_eq!(out[1], 2);
        assert_eq!(out[0], 4);
    }

    #[test]
    fn rotate_r180_flips() {
        let page: Vec<u8> = (0..6).collect();
        let (out, w, h) = rotate(page.clone(), 2, 3, Rotation::R180);
        assert_eq!((w, h), (2, 3));
        assert_eq!(out[0], page[5]);
        assert_eq!(out[5], page[0]);
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn fit_scales_down_to_target() {
        let src = SourcePage {
            width_px: 8,
            height_px: 8,
            dpi: Some(Dpi::square(203)),
            index: 1,
        };
        let target = page_setup(4, 4, 203);
        let mut fitter = Fitter::new(src, &target, Scaling::Fit, Rotation::R0);
        let mut bands = Vec::new();
        let mut sink = |band: GrayBand<'_>| {
            bands.push((band.y, band.rows, band.width, band.data.to_vec()));
            Ok(())
        };
        let mut source = fake_source(8, 8);
        fitter.process(&mut source, &mut sink).unwrap();
        assert_eq!(bands.len(), 4);
        assert_eq!(bands[0].2, 4);
        // All-black source stays (near) black through the resizer.
        assert!(bands.iter().all(|b| b.3.iter().all(|&p| p < 2)));
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn fill_crops_overflow() {
        let src = SourcePage {
            width_px: 8,
            height_px: 4,
            dpi: Some(Dpi::square(203)),
            index: 1,
        };
        let target = page_setup(4, 4, 203);
        let mut fitter = Fitter::new(src, &target, Scaling::Fill, Rotation::R0);
        let mut bands = Vec::new();
        let mut sink = |band: GrayBand<'_>| {
            bands.push((band.y, band.rows, band.width, band.data.to_vec()));
            Ok(())
        };
        let mut source = fake_source(8, 4);
        fitter.process(&mut source, &mut sink).unwrap();
        assert_eq!(bands.len(), 4);
        // Fill scales 8x4 to 8x4 (factor 1) and centres: full-bleed black.
        assert!(bands.iter().all(|b| b.3.iter().all(|&p| p < 2)));
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn auto_equal_size_is_none() {
        let src = SourcePage {
            width_px: 4,
            height_px: 4,
            dpi: Some(Dpi::square(203)),
            index: 1,
        };
        let target = page_setup(4, 4, 203);
        let mut fitter = Fitter::new(src, &target, Scaling::Auto, Rotation::R0);
        let mut bands = Vec::new();
        let mut sink = |band: GrayBand<'_>| {
            bands.push((band.y, band.rows, band.width, band.data.to_vec()));
            Ok(())
        };
        let mut source = fake_source(4, 4);
        fitter.process(&mut source, &mut sink).unwrap();
        assert_eq!(bands.len(), 4);
        assert!(bands.iter().all(|b| b.3.iter().all(|&p| p == 0)));
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn auto_does_not_upscale_a_smaller_page() {
        let src = SourcePage {
            width_px: 2,
            height_px: 2,
            dpi: Some(Dpi::square(203)),
            index: 1,
        };
        let target = page_setup(4, 4, 203);
        let mut fitter = Fitter::new(src, &target, Scaling::Auto, Rotation::R0);
        let mut bands = Vec::new();
        let mut sink = |band: GrayBand<'_>| {
            bands.push((band.y, band.rows, band.width, band.data.to_vec()));
            Ok(())
        };
        let mut source = fake_source(2, 2);
        fitter.process(&mut source, &mut sink).unwrap();
        // A 2x2 page on a 4x4 label stays 2x2, so the bands are not full-bleed.
        assert!(
            bands.iter().any(|band| band.3.iter().any(|&p| p > 200)),
            "the page must not be scaled up to fill the label"
        );
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn rotated_page_fills_target() {
        let src = SourcePage {
            width_px: 4,
            height_px: 2,
            dpi: Some(Dpi::square(203)),
            index: 1,
        };
        let target = page_setup(2, 4, 203);
        let mut fitter = Fitter::new(src, &target, Scaling::None, Rotation::R90);
        let mut bands = Vec::new();
        let mut sink = |band: GrayBand<'_>| {
            bands.push((band.y, band.rows, band.width, band.data.to_vec()));
            Ok(())
        };
        let mut source = fake_source(4, 2);
        fitter.process(&mut source, &mut sink).unwrap();
        assert_eq!(bands.len(), 4);
        assert!(bands.iter().all(|b| b.3.iter().all(|&p| p == 0)));
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn fit_resamples_source_dpi_to_target() {
        // 20 px at 400 dpi is 10 dots at the 200 dpi target; Fit to a 20x20
        // target scales by 2 in physical terms and must exactly fill it.
        let src = SourcePage {
            width_px: 20,
            height_px: 20,
            dpi: Some(Dpi::square(400)),
            index: 1,
        };
        let target = page_setup(20, 20, 200);
        let mut fitter = Fitter::new(src, &target, Scaling::Fit, Rotation::R0);
        let mut bands = Vec::new();
        let mut sink = |band: GrayBand<'_>| {
            bands.push((band.y, band.rows, band.width, band.data.to_vec()));
            Ok(())
        };
        let mut source = fake_source(20, 20);
        fitter.process(&mut source, &mut sink).unwrap();
        assert_eq!(bands.len(), 20);
        assert_eq!(bands[19].0, 19);
        assert!(bands.iter().all(|b| b.3.iter().all(|&p| p < 2)));
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn scaled_size_backstop_rejects_hostile_input() {
        // An extreme aspect ratio with Fill would allocate ~80 Mpx; the
        // backstop must reject it instead.
        let src = SourcePage {
            width_px: 5_000_000,
            height_px: 1,
            dpi: Some(Dpi::square(203)),
            index: 1,
        };
        let target = page_setup(4, 4, 203);
        let mut fitter = Fitter::new(src, &target, Scaling::Fill, Rotation::R0);
        let mut sink = |_band: GrayBand<'_>| Ok(());
        let mut source = fake_source(5_000_000, 1);
        assert!(fitter.process(&mut source, &mut sink).is_err());
    }
    #[test]
    #[allow(clippy::unwrap_used)]
    fn banded_resize_matches_full_image_at_band_boundaries() {
        for (w, h, width, height) in [
            (100, 2000, 799, 15980),
            (257, 511, 1025, 4097),
            (513, 1013, 1600, 3200),
            (1200, 2000, 2400, 4000), // integer/Box, many bands
            (2000, 3000, 1800, 2400), // Lanczos downsampling
            (100, 1500, 1799, 3300),  // reduced ratio 11/5, short final band
            (1500, 2000, 2300, 2400), // reduced ratio 6/5
        ] {
            let page: Vec<u8> = (0..w * h)
                .map(|i| ((i * 73 + i / w * 19) % 251) as u8)
                .collect();
            let factor = width as f64 / w as f64;
            let reference = resize_gray(&page, w, h, width, height, factor).unwrap();
            let mut banded = ScaledPage::new(page, w, h, width, height, factor).unwrap();
            assert!(banded.source.is_some(), "must exercise banded path");
            for y in 0..height {
                assert!(
                    banded.row(y).unwrap() == &reference[y * width..(y + 1) * width],
                    "{w}x{h} -> {width}x{height}, row {y}"
                );
            }
        }
    }
}
