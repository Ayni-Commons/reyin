//! PNG decoder.

use std::io::{Cursor, Read};

use crate::limits::Limits;
use crate::source::{GrayBandInfo, GraySource, SourcePage};
use reyin_model::{Error, ErrorCode, units::Dpi};

pub(crate) struct PngSource {
    limits: Limits,
    page_index: u32,
    reader: Option<png::Reader<Cursor<Vec<u8>>>>,
    current_page: Option<SourcePage>,
    row_y: u32,
}

impl PngSource {
    pub(crate) fn open<R: Read>(reader: R, limits: Limits) -> Result<Box<dyn GraySource>, Error> {
        let mut data = Vec::new();
        reader
            .take(limits.max_bytes.saturating_add(1))
            .read_to_end(&mut data)
            .map_err(|e| {
                Error::new(ErrorCode::EInvalidDocument, format!("PNG read failed: {e}"))
            })?;
        if data.len() as u64 > limits.max_bytes {
            return Err(Error::new(
                ErrorCode::EDocumentTooLarge,
                "PNG exceeds byte limit",
            ));
        }
        let cursor = Cursor::new(data);
        let mut decoder = png::Decoder::new(cursor);
        decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
        let reader = decoder.read_info().map_err(png_err)?;
        Ok(Box::new(Self {
            limits,
            page_index: 0,
            reader: Some(reader),
            current_page: None,
            row_y: 0,
        }))
    }

    fn start_next_page(&mut self) -> Result<Option<SourcePage>, Error> {
        if self.page_index > 0 {
            // Single-frame PNG support only for now.
            return Ok(None);
        }
        let reader = self
            .reader
            .as_ref()
            .ok_or_else(|| Error::new(ErrorCode::EInternal, "PNG reader missing"))?;
        let info = reader.info();
        let width = info.width;
        let height = info.height;
        if width == 0 || height == 0 {
            return Err(Error::new(ErrorCode::EInvalidDocument, "PNG has zero size"));
        }
        if width > self.limits.max_width_px || height > self.limits.max_height_px {
            return Err(Error::new(
                ErrorCode::EDocumentTooLarge,
                "PNG dimensions exceed limit",
            ));
        }
        let pixel_count = u64::from(width) * u64::from(height);
        if pixel_count > self.limits.max_bytes {
            return Err(Error::new(
                ErrorCode::EDocumentTooLarge,
                "PNG pixel count exceeds byte limit",
            ));
        }
        let dpi = png_dpi(info);
        self.page_index = 1;
        let page = SourcePage {
            width_px: width,
            height_px: height,
            dpi,
            index: 1,
        };
        self.current_page = Some(page);
        self.row_y = 0;
        Ok(Some(page))
    }
}

/// Convert the pHYs chunk to DPI; `None` when absent or implausible.
fn png_dpi(info: &png::Info<'_>) -> Option<Dpi> {
    let pd = info.pixel_dims?;
    if !matches!(pd.unit, png::Unit::Meter) {
        return None;
    }
    let to_dpi = |ppu: u32| (f64::from(ppu) * 0.0254).round() as u32;
    let (x, y) = (to_dpi(pd.xppu), to_dpi(pd.yppu));
    let plausible = |v: u32| (1..=4800).contains(&v);
    if plausible(x) && plausible(y) {
        Some(Dpi {
            x: x as u16,
            y: y as u16,
        })
    } else {
        None
    }
}

impl GraySource for PngSource {
    fn next_page(&mut self) -> Result<Option<SourcePage>, Error> {
        if self.current_page.is_some() {
            // A page is in progress; finish it first.
            return Ok(self.current_page);
        }
        self.start_next_page()
    }

    fn next_band(
        &mut self,
        max_rows: u32,
        buf: &mut Vec<u8>,
    ) -> Result<Option<GrayBandInfo>, Error> {
        let page = self.current_page.ok_or_else(|| {
            Error::new(ErrorCode::EInternal, "next_band called without active page")
        })?;
        let reader = self
            .reader
            .as_mut()
            .ok_or_else(|| Error::new(ErrorCode::EInternal, "next_band called without reader"))?;
        if self.row_y >= page.height_px {
            self.current_page = None;
            self.reader = None;
            return Ok(None);
        }
        let rows = max_rows.min(page.height_px - self.row_y).max(1);
        let width = page.width_px as usize;
        let (color_type, _) = reader.output_color_type();
        buf.clear();
        buf.resize(rows as usize * width, 255);
        for i in 0..rows {
            let row = reader.next_row().map_err(png_err).and_then(|r| {
                r.ok_or_else(|| Error::new(ErrorCode::EInvalidDocument, "PNG truncated"))
            });
            let row = match row {
                Ok(row) => row,
                Err(e) => {
                    // Poison the page so a retrying caller cannot loop forever.
                    self.current_page = None;
                    self.reader = None;
                    return Err(e);
                }
            };
            gray_row(
                row.data(),
                color_type,
                width,
                &mut buf[i as usize * width..],
            );
        }
        let y = self.row_y;
        self.row_y += rows;
        Ok(Some(GrayBandInfo {
            y,
            rows,
            width: page.width_px,
            stride: width,
        }))
    }
}

#[allow(clippy::chunks_exact_to_as_chunks)]
fn gray_row(data: &[u8], color_type: png::ColorType, width: usize, out: &mut [u8]) {
    match color_type {
        png::ColorType::Grayscale => {
            out[..width].copy_from_slice(&data[..width]);
        }
        png::ColorType::Rgb => {
            for (x, pixel) in data[..width * 3].chunks_exact(3).enumerate() {
                let [r, g, b] = [pixel[0], pixel[1], pixel[2]];
                out[x] = rgb_to_gray(r, g, b);
            }
        }
        png::ColorType::Rgba => {
            for (x, pixel) in data[..width * 4].chunks_exact(4).enumerate() {
                let [r, g, b, a] = [pixel[0], pixel[1], pixel[2], pixel[3]];
                let gray = rgb_to_gray(r, g, b);
                out[x] = blend_white(gray, a);
            }
        }
        png::ColorType::GrayscaleAlpha => {
            for (x, pixel) in data[..width * 2].chunks_exact(2).enumerate() {
                let [gray, a] = [pixel[0], pixel[1]];
                out[x] = blend_white(gray, a);
            }
        }
        _ => {
            // Indexed should have been expanded by TRANSFORM_EXPAND.
            out[..width].fill(128);
        }
    }
}

fn rgb_to_gray(r: u8, g: u8, b: u8) -> u8 {
    // Rec. 601 luma.
    let y = 0.299 * f64::from(r) + 0.587 * f64::from(g) + 0.114 * f64::from(b);
    y as u8
}

fn blend_white(gray: u8, alpha: u8) -> u8 {
    let a = f64::from(alpha) / 255.0;
    let g = f64::from(gray);
    ((g * a) + (255.0 * (1.0 - a))) as u8
}

fn png_err(e: png::DecodingError) -> Error {
    Error::new(
        ErrorCode::EInvalidDocument,
        format!("PNG decode error: {e}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::unwrap_used)]
    fn gray_png() -> Vec<u8> {
        let mut data = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut data, 2, 2);
            encoder.set_color(png::ColorType::Grayscale);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&[0, 255, 128, 128]).unwrap();
            writer.finish().unwrap();
        }
        data
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn decodes_grayscale_png() {
        let limits = Limits::default();
        let data = gray_png();
        let mut src = PngSource::open(data.as_slice(), limits).unwrap();
        let page = src.next_page().unwrap().unwrap();
        assert_eq!(page.width_px, 2);
        assert_eq!(page.height_px, 2);
        let mut buf = Vec::new();
        let band = src.next_band(2, &mut buf).unwrap().unwrap();
        assert_eq!(band.rows, 2);
        assert_eq!(band.width, 2);
        assert_eq!(buf, vec![0, 255, 128, 128]);
        assert!(src.next_band(2, &mut buf).unwrap().is_none());
        assert!(src.next_page().unwrap().is_none());
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn reads_phys_dpi() {
        let mut data = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut data, 2, 2);
            encoder.set_color(png::ColorType::Grayscale);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_pixel_dims(Some(png::PixelDimensions {
                xppu: 11_811, // 300 dpi in pixels per metre
                yppu: 11_811,
                unit: png::Unit::Meter,
            }));
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&[0, 255, 128, 128]).unwrap();
            writer.finish().unwrap();
        }
        let limits = Limits::default();
        let mut src = PngSource::open(data.as_slice(), limits).unwrap();
        let page = src.next_page().unwrap().unwrap();
        assert_eq!(page.dpi, Some(Dpi { x: 300, y: 300 }));
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn band_error_poisons_page() {
        // A truncated PNG must fail the band read and then report no more
        // pages, never return the same page to a retrying caller.
        let data = include_bytes!("../../../tests/fixtures/inputs/hostile/truncated.png");
        let limits = Limits::default();
        let mut src = PngSource::open(data.as_slice(), limits).unwrap();
        src.next_page().unwrap();
        let mut buf = Vec::new();
        let result = (|| {
            while src.next_band(64, &mut buf)?.is_some() {}
            Ok::<(), Error>(())
        })();
        assert!(result.is_err());
        assert!(src.next_page().unwrap().is_none());
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn rejects_oversized_png() {
        let limits = Limits {
            max_width_px: 1,
            max_height_px: 1,
            max_pages: 1,
            max_bytes: 1024 * 1024,
        };
        let data = gray_png();
        let mut src = PngSource::open(data.as_slice(), limits).unwrap();
        assert!(src.next_page().is_err());
    }
}
