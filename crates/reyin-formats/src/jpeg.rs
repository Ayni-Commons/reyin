//! JPEG decoder.

use std::io::Read;

use crate::limits::Limits;
use crate::source::{GrayBandInfo, GraySource, SourcePage};
use reyin_model::{Error, ErrorCode, units::Dpi};

pub(crate) struct JpegSource {
    decoded: Vec<u8>,
    width: u32,
    height: u32,
    stride: usize,
    dpi: Option<Dpi>,
    row_y: u32,
    done: bool,
}

impl JpegSource {
    pub(crate) fn open<R: Read>(reader: R, limits: Limits) -> Result<Box<dyn GraySource>, Error> {
        let mut data = Vec::new();
        reader
            .take(limits.max_bytes.saturating_add(1))
            .read_to_end(&mut data)
            .map_err(|e| {
                Error::new(
                    ErrorCode::EInvalidDocument,
                    format!("JPEG read failed: {e}"),
                )
            })?;
        if data.len() as u64 > limits.max_bytes {
            return Err(Error::new(
                ErrorCode::EDocumentTooLarge,
                "JPEG exceeds byte limit",
            ));
        }
        let options = zune_jpeg::zune_core::options::DecoderOptions::default()
            .jpeg_set_out_colorspace(zune_jpeg::zune_core::colorspace::ColorSpace::RGB);
        let mut decoder = zune_jpeg::JpegDecoder::new_with_options(&data[..], options);
        decoder.decode_headers().map_err(jpeg_err)?;
        let info = decoder
            .info()
            .ok_or_else(|| Error::new(ErrorCode::EInvalidDocument, "JPEG header missing"))?;
        let width = u32::from(info.width);
        let height = u32::from(info.height);
        if width == 0 || height == 0 {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                "JPEG has zero size",
            ));
        }
        if width > limits.max_width_px || height > limits.max_height_px {
            return Err(Error::new(
                ErrorCode::EDocumentTooLarge,
                "JPEG dimensions exceed limit",
            ));
        }
        // Decoded RGB is 3 bytes per pixel.
        let pixel_count = u64::from(width) * u64::from(height) * 3;
        if pixel_count > limits.max_bytes {
            return Err(Error::new(
                ErrorCode::EDocumentTooLarge,
                "JPEG pixel count exceeds byte limit",
            ));
        }
        let decoded = decoder.decode().map_err(jpeg_err)?;
        let stride = width as usize * 3;
        if decoded.len() < stride * height as usize {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                "JPEG decode truncated",
            ));
        }
        // JFIF density units: 0 = aspect ratio only, 1 = dots/inch,
        // 2 = dots/cm. Implausible values are dropped.
        let dpi = match info.pixel_density {
            1 => jfif_dpi(u32::from(info.x_density), u32::from(info.y_density)),
            2 => jfif_dpi(
                (f64::from(info.x_density) * 2.54).round() as u32,
                (f64::from(info.y_density) * 2.54).round() as u32,
            ),
            _ => None,
        };
        Ok(Box::new(Self {
            decoded,
            width,
            height,
            stride,
            dpi,
            row_y: 0,
            done: false,
        }))
    }
}

impl GraySource for JpegSource {
    fn next_page(&mut self) -> Result<Option<SourcePage>, Error> {
        if self.done {
            return Ok(None);
        }
        self.done = true;
        Ok(Some(SourcePage {
            width_px: self.width,
            height_px: self.height,
            dpi: self.dpi,
            index: 1,
        }))
    }

    fn next_band(
        &mut self,
        max_rows: u32,
        buf: &mut Vec<u8>,
    ) -> Result<Option<GrayBandInfo>, Error> {
        if self.row_y >= self.height {
            return Ok(None);
        }
        let rows = max_rows.min(self.height - self.row_y).max(1);
        let width = self.width as usize;
        buf.clear();
        buf.resize(rows as usize * width, 255);
        for i in 0..rows {
            let row_start = (self.row_y + i) as usize * self.stride;
            let row = &self.decoded[row_start..row_start + self.stride];
            #[allow(clippy::chunks_exact_to_as_chunks)]
            for (x, pixel) in row.chunks_exact(3).enumerate() {
                buf[i as usize * width + x] = rgb_to_gray(pixel[0], pixel[1], pixel[2]);
            }
        }
        let y = self.row_y;
        self.row_y += rows;
        Ok(Some(GrayBandInfo {
            y,
            rows,
            width: self.width,
            stride: width,
        }))
    }
}

/// Build a DPI from JFIF densities, rejecting implausible claims.
fn jfif_dpi(x: u32, y: u32) -> Option<Dpi> {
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

fn rgb_to_gray(r: u8, g: u8, b: u8) -> u8 {
    let y = 0.299 * f64::from(r) + 0.587 * f64::from(g) + 0.114 * f64::from(b);
    y as u8
}

fn jpeg_err(e: zune_jpeg::errors::DecodeErrors) -> Error {
    Error::new(
        ErrorCode::EInvalidDocument,
        format!("JPEG decode error: {e}"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[allow(clippy::unwrap_used)]
    fn rgb_jpeg() -> Vec<u8> {
        // Build a tiny 2×2 RGB JPEG using the image crate.
        let mut data = Vec::new();
        {
            let mut encoder = image::codecs::jpeg::JpegEncoder::new(&mut data);
            let img = vec![0u8, 255, 128, 128, 64, 64, 192, 192, 192, 255, 255, 255];
            encoder
                .encode(&img, 2, 2, image::ExtendedColorType::Rgb8)
                .unwrap();
        }
        data
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn decodes_rgb_jpeg() {
        let limits = Limits::default();
        let data = rgb_jpeg();
        let mut src = JpegSource::open(data.as_slice(), limits).unwrap();
        let page = src.next_page().unwrap().unwrap();
        assert_eq!(page.width_px, 2);
        assert_eq!(page.height_px, 2);
        let mut buf = Vec::new();
        let band = src.next_band(2, &mut buf).unwrap().unwrap();
        assert_eq!(band.rows, 2);
        assert_eq!(band.width, 2);
        assert_eq!(buf.len(), 4);
        assert!(src.next_band(2, &mut buf).unwrap().is_none());
        assert!(src.next_page().unwrap().is_none());
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn rejects_oversized_jpeg() {
        let limits = Limits {
            max_width_px: 1,
            max_height_px: 1,
            max_pages: 1,
            max_bytes: 1024 * 1024,
        };
        let data = rgb_jpeg();
        assert!(JpegSource::open(data.as_slice(), limits).is_err());
    }
}
