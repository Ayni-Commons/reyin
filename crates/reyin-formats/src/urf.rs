//! Apple URF decoder.

use std::io::{Cursor, Read};

use crate::limits::Limits;
use crate::source::{GrayBandInfo, GraySource, SourcePage};
use reyin_model::{Error, ErrorCode, units::Dpi};

const URF_MAGIC: &[u8] = b"UNIRAST\0";

pub(crate) struct UrfSource {
    cursor: Cursor<Vec<u8>>,
    limits: Limits,
    page_index: u32,
    page_count: u32,
    current_page: Option<PageState>,
}

struct PageState {
    width: u32,
    height: u32,
    dpi: Dpi,
    bpp: u8,
    rows_left: u32,
    line_repeat: u32,
    row_buffer: Vec<u8>,
}

impl UrfSource {
    pub(crate) fn open<R: Read>(reader: R, limits: Limits) -> Result<Box<dyn GraySource>, Error> {
        let mut data = Vec::new();
        reader
            .take(limits.max_bytes.saturating_add(1))
            .read_to_end(&mut data)
            .map_err(|e| Error::new(ErrorCode::EInvalidDocument, format!("URF read: {e}")))?;
        if data.len() as u64 > limits.max_bytes {
            return Err(Error::new(
                ErrorCode::EDocumentTooLarge,
                "URF exceeds byte limit",
            ));
        }
        Ok(Box::new(Self {
            cursor: Cursor::new(data),
            limits,
            page_index: 0,
            page_count: 0,
            current_page: None,
        }))
    }

    fn read_u32_be(&mut self) -> Result<u32, Error> {
        let mut buf = [0u8; 4];
        self.cursor
            .read_exact(&mut buf)
            .map_err(|e| Error::new(ErrorCode::EInvalidDocument, format!("URF read: {e}")))?;
        Ok(u32::from_be_bytes(buf))
    }

    fn read_u8(&mut self) -> Result<u8, Error> {
        let mut buf = [0u8; 1];
        self.cursor
            .read_exact(&mut buf)
            .map_err(|e| Error::new(ErrorCode::EInvalidDocument, format!("URF read: {e}")))?;
        Ok(buf[0])
    }

    fn start_next_page(&mut self) -> Result<Option<SourcePage>, Error> {
        if self.page_index == 0 {
            let mut magic = [0u8; 8];
            self.cursor
                .read_exact(&mut magic)
                .map_err(|e| Error::new(ErrorCode::EInvalidDocument, format!("URF read: {e}")))?;
            if magic != URF_MAGIC {
                return Err(Error::new(
                    ErrorCode::EInvalidDocument,
                    "URF magic mismatch",
                ));
            }
            self.page_count = self.read_u32_be()?;
        }
        if self.page_count != 0 && self.page_index >= self.page_count {
            return Ok(None);
        }
        if self.page_index >= self.limits.max_pages {
            return Err(Error::new(
                ErrorCode::EDocumentTooLarge,
                "URF page count limit",
            ));
        }
        let bpp = self.read_u8()?;
        let color_space = self.read_u8()?;
        let _duplex = self.read_u8()?;
        let _quality = self.read_u8()?;
        let mut reserved = [0u8; 4];
        self.cursor
            .read_exact(&mut reserved)
            .map_err(|e| Error::new(ErrorCode::EInvalidDocument, format!("URF read: {e}")))?;
        let width = self.read_u32_be()?;
        let height = self.read_u32_be()?;
        let resolution = self.read_u32_be()?;
        let mut reserved2 = [0u8; 8];
        self.cursor
            .read_exact(&mut reserved2)
            .map_err(|e| Error::new(ErrorCode::EInvalidDocument, format!("URF read: {e}")))?;

        if width == 0 || height == 0 {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                "URF zero page size",
            ));
        }
        if width > self.limits.max_width_px || height > self.limits.max_height_px {
            return Err(Error::new(
                ErrorCode::EDocumentTooLarge,
                "URF page dimensions exceed limit",
            ));
        }
        let bytes_per_pixel = match bpp {
            8 => 1u64,
            24 => 3u64,
            _ => {
                return Err(Error::new(
                    ErrorCode::EUnsupportedFormat,
                    format!("URF bits per pixel {bpp}"),
                ));
            }
        };
        let pixel_count = u64::from(width) * u64::from(height);
        if pixel_count * bytes_per_pixel > self.limits.max_bytes {
            return Err(Error::new(
                ErrorCode::EDocumentTooLarge,
                "URF page exceeds byte limit",
            ));
        }
        if !matches!(color_space, 0 | 1) {
            return Err(Error::new(
                ErrorCode::EUnsupportedFormat,
                format!("URF colour space {color_space}"),
            ));
        }

        self.page_index += 1;
        if !(1..=4800).contains(&resolution) {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!("URF implausible resolution {resolution}"),
            ));
        }
        let dpi = Dpi::square(resolution as u16);
        self.current_page = Some(PageState {
            width,
            height,
            dpi,
            bpp,
            rows_left: height,
            line_repeat: 0,
            row_buffer: Vec::new(),
        });
        Ok(Some(SourcePage {
            width_px: width,
            height_px: height,
            dpi: Some(dpi),
            index: self.page_index,
        }))
    }

    fn state(&self) -> Result<&PageState, Error> {
        self.current_page
            .as_ref()
            .ok_or_else(|| Error::new(ErrorCode::EInternal, "URF no active page"))
    }

    fn state_mut(&mut self) -> &mut PageState {
        self.current_page
            .as_mut()
            .expect("URF active page must exist here")
    }

    fn decode_row(&mut self) -> Result<(), Error> {
        let (bpp, width) = {
            let state = self.state()?;
            if state.line_repeat > 0 {
                self.state_mut().line_repeat -= 1;
                return Ok(());
            }
            (state.bpp, state.width)
        };
        let bytes_per_pixel = match bpp {
            8 => 1,
            24 => 3,
            _ => unreachable!(),
        };
        let width = width as usize;
        let mut row = vec![255u8; width];
        let mut written = 0usize;
        let repeat = self.read_u8()?;
        self.state_mut().line_repeat = u32::from(repeat);
        while written < width {
            let ctrl = self.read_u8()?;
            match ctrl {
                0..=127 => {
                    let count = (ctrl as usize) + 1;
                    let pixel = read_pixel(&mut self.cursor, bytes_per_pixel)?;
                    let gray = pixel_to_gray(&pixel, bpp);
                    for i in 0..count {
                        if written + i >= width {
                            break;
                        }
                        row[written + i] = gray;
                    }
                    written += count;
                }
                128 => {
                    // fill rest with white (already filled)
                    written = width;
                }
                129..=255 => {
                    let count = (257 - ctrl as u16) as usize;
                    for i in 0..count {
                        if written + i >= width {
                            break;
                        }
                        let pixel = read_pixel(&mut self.cursor, bytes_per_pixel)?;
                        row[written + i] = pixel_to_gray(&pixel, bpp);
                    }
                    written += count;
                }
            }
        }
        self.state_mut().row_buffer = row;
        Ok(())
    }
}

fn read_pixel(cursor: &mut Cursor<Vec<u8>>, bytes: usize) -> Result<Vec<u8>, Error> {
    let mut pixel = vec![0u8; bytes];
    cursor
        .read_exact(&mut pixel)
        .map_err(|e| Error::new(ErrorCode::EInvalidDocument, format!("URF read pixel: {e}")))?;
    Ok(pixel)
}

fn pixel_to_gray(pixel: &[u8], bpp: u8) -> u8 {
    match bpp {
        8 => pixel[0],
        24 => {
            let [r, g, b] = [pixel[0], pixel[1], pixel[2]];
            let y = 0.299 * f64::from(r) + 0.587 * f64::from(g) + 0.114 * f64::from(b);
            y as u8
        }
        _ => 128,
    }
}

impl GraySource for UrfSource {
    fn next_page(&mut self) -> Result<Option<SourcePage>, Error> {
        if let Some(state) = self.current_page.as_ref() {
            return Ok(Some(SourcePage {
                width_px: state.width,
                height_px: state.height,
                dpi: Some(state.dpi),
                index: self.page_index,
            }));
        }
        self.start_next_page()
    }

    fn next_band(
        &mut self,
        max_rows: u32,
        buf: &mut Vec<u8>,
    ) -> Result<Option<GrayBandInfo>, Error> {
        let (rows_left, width, height) = {
            let state = self
                .current_page
                .as_ref()
                .ok_or_else(|| Error::new(ErrorCode::EInternal, "URF no active page"))?;
            if state.rows_left == 0 {
                self.current_page = None;
                return Ok(None);
            }
            (state.rows_left, state.width, state.height)
        };
        let rows = max_rows.min(rows_left).max(1) as usize;
        let width_usize = width as usize;
        buf.clear();
        buf.resize(rows * width_usize, 255);
        for i in 0..rows {
            if let Err(e) = self.decode_row() {
                // Poison the page so a retrying caller cannot loop forever.
                self.current_page = None;
                return Err(e);
            }
            let row_buffer = &self
                .state()
                .expect("URF active page must exist here")
                .row_buffer;
            buf[i * width_usize..(i + 1) * width_usize].copy_from_slice(row_buffer);
        }
        let y = height - rows_left;
        self.state_mut().rows_left -= rows as u32;
        Ok(Some(GrayBandInfo {
            y,
            rows: rows as u32,
            width,
            stride: width_usize,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_urf_grey(width: u32, height: u32, pixels: &[u8]) -> Vec<u8> {
        let mut data = Vec::new();
        data.extend_from_slice(URF_MAGIC);
        data.extend_from_slice(&1u32.to_be_bytes());
        data.push(8); // bpp
        data.push(0); // colour space sgray
        data.push(0); // duplex
        data.push(0); // quality
        data.extend_from_slice(&[0u8; 4]); // reserved
        data.extend_from_slice(&width.to_be_bytes());
        data.extend_from_slice(&height.to_be_bytes());
        data.extend_from_slice(&203u32.to_be_bytes()); // resolution
        data.extend_from_slice(&[0u8; 8]); // reserved
        // one line, literal, no repeat
        for _ in 0..height {
            data.push(0); // line repeat = 1
            data.push(128 + width as u8 - 1); // literal count
            data.extend_from_slice(&pixels[..width as usize]);
        }
        data
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn band_error_poisons_page() {
        // A decode error must not leave the page active, or a retrying caller
        // loops forever on `next_page` (found by fuzzing the urf target).
        let pixels = vec![0u8, 255, 128, 128];
        let data = encode_urf_grey(4, 2, &pixels);
        // Truncate mid-row: the second row's pixels are missing.
        let data = &data[..data.len() - 3];
        let limits = Limits::default();
        let mut src = UrfSource::open(data, limits).unwrap();
        src.next_page().unwrap();
        let mut buf = Vec::new();
        let result = (|| {
            while src.next_band(64, &mut buf)?.is_some() {}
            Ok::<(), Error>(())
        })();
        assert!(result.is_err());
        // The failed page is gone: no page is ever returned twice.
        assert!(src.next_page().unwrap().is_none());
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn rejects_implausible_resolution() {
        let pixels = vec![0u8, 255, 128, 128];
        let mut data = encode_urf_grey(4, 1, &pixels);
        // Resolution field: 8 (magic) + 4 (count) + 8 (bpp/cs/duplex/quality
        // + reserved) + 8 (width/height) = byte offset 28.
        data[28..32].copy_from_slice(&70_000u32.to_be_bytes());
        let limits = Limits::default();
        let mut src = UrfSource::open(data.as_slice(), limits).unwrap();
        assert!(src.next_page().is_err());
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn decodes_urf_grey() {
        let pixels = vec![0u8, 255, 128, 128];
        let data = encode_urf_grey(4, 1, &pixels);
        let limits = Limits::default();
        let mut src = UrfSource::open(data.as_slice(), limits).unwrap();
        let page = src.next_page().unwrap().unwrap();
        assert_eq!(page.width_px, 4);
        assert_eq!(page.height_px, 1);
        let mut buf = Vec::new();
        let band = src.next_band(1, &mut buf).unwrap().unwrap();
        assert_eq!(band.rows, 1);
        assert_eq!(buf, pixels);
    }
}
