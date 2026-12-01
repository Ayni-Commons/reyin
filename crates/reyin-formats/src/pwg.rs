//! PWG Raster decoder.

use std::io::{Cursor, Read};

use crate::limits::Limits;
use crate::source::{GrayBandInfo, GraySource, SourcePage};
use reyin_model::{Error, ErrorCode, units::Dpi};

const PWG_HEADER_SIZE: usize = 1796;
const PWG_MAGIC: &[u8] = b"PwgRaster\0";

const OFFSET_HW_RES_X: usize = 276;
const OFFSET_HW_RES_Y: usize = 280;
const OFFSET_ORIENTATION: usize = 344;
const OFFSET_WIDTH: usize = 372;
const OFFSET_HEIGHT: usize = 376;
const OFFSET_BITS_PER_COLOR: usize = 384;
const OFFSET_BITS_PER_PIXEL: usize = 388;
const OFFSET_BYTES_PER_LINE: usize = 392;
const OFFSET_COLOR_ORDER: usize = 396;
const OFFSET_COLOR_SPACE: usize = 400;

pub(crate) struct PwgSource {
    cursor: Cursor<Vec<u8>>,
    limits: Limits,
    page_index: u32,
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

impl PwgSource {
    pub(crate) fn open<R: Read>(reader: R, limits: Limits) -> Result<Box<dyn GraySource>, Error> {
        let mut data = Vec::new();
        reader
            .take(limits.max_bytes.saturating_add(1))
            .read_to_end(&mut data)
            .map_err(|e| Error::new(ErrorCode::EInvalidDocument, format!("PWG read: {e}")))?;
        if data.len() as u64 > limits.max_bytes {
            return Err(Error::new(
                ErrorCode::EDocumentTooLarge,
                "PWG exceeds byte limit",
            ));
        }
        Ok(Box::new(Self {
            cursor: Cursor::new(data),
            limits,
            page_index: 0,
            current_page: None,
        }))
    }

    fn read_u32_at(header: &[u8], offset: usize) -> Result<u32, Error> {
        let bytes = header
            .get(offset..offset + 4)
            .ok_or_else(|| Error::new(ErrorCode::EInvalidDocument, "PWG header too short"))?;
        Ok(u32::from_be_bytes(bytes.try_into().expect("4 bytes")))
    }

    fn read_u8(&mut self) -> Result<u8, Error> {
        let mut buf = [0u8; 1];
        self.cursor
            .read_exact(&mut buf)
            .map_err(|e| Error::new(ErrorCode::EInvalidDocument, format!("PWG read: {e}")))?;
        Ok(buf[0])
    }

    fn start_next_page(&mut self) -> Result<Option<SourcePage>, Error> {
        let remaining = self.cursor.get_ref().len() as u64 - self.cursor.position();
        if remaining == 0 {
            return Ok(None);
        }
        if self.page_index >= self.limits.max_pages {
            return Err(Error::new(
                ErrorCode::EDocumentTooLarge,
                "PWG page count limit",
            ));
        }
        // Each page starts with the 4-byte "RaS2" sync word; tolerate writers
        // that emit the header directly.
        let mut prefix = [0u8; 4];
        self.cursor
            .read_exact(&mut prefix)
            .map_err(|e| Error::new(ErrorCode::EInvalidDocument, format!("PWG sync: {e}")))?;
        if &prefix == b"RaS2" {
            // Sync consumed; the page header follows.
        } else if prefix == PWG_MAGIC[..4] {
            self.cursor.set_position(self.cursor.position() - 4);
        } else {
            return Err(Error::new(ErrorCode::EInvalidDocument, "PWG sync mismatch"));
        }
        let mut header = vec![0u8; PWG_HEADER_SIZE];
        self.cursor
            .read_exact(&mut header)
            .map_err(|e| Error::new(ErrorCode::EInvalidDocument, format!("PWG header: {e}")))?;
        if !header.starts_with(PWG_MAGIC) {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                "PWG magic mismatch",
            ));
        }

        let width = Self::read_u32_at(&header, OFFSET_WIDTH)?;
        let height = Self::read_u32_at(&header, OFFSET_HEIGHT)?;
        let bits_per_color = Self::read_u32_at(&header, OFFSET_BITS_PER_COLOR)?;
        let bits_per_pixel = Self::read_u32_at(&header, OFFSET_BITS_PER_PIXEL)?;
        let bytes_per_line = Self::read_u32_at(&header, OFFSET_BYTES_PER_LINE)?;
        let color_order = Self::read_u32_at(&header, OFFSET_COLOR_ORDER)?;
        let color_space = Self::read_u32_at(&header, OFFSET_COLOR_SPACE)?;
        let resolution_x = Self::read_u32_at(&header, OFFSET_HW_RES_X)?;
        let resolution_y = Self::read_u32_at(&header, OFFSET_HW_RES_Y)?;
        let _orientation = Self::read_u32_at(&header, OFFSET_ORIENTATION)?;

        if width == 0 || height == 0 {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                "PWG zero page size",
            ));
        }
        if width > self.limits.max_width_px || height > self.limits.max_height_px {
            return Err(Error::new(
                ErrorCode::EDocumentTooLarge,
                "PWG page dimensions exceed limit",
            ));
        }

        let (bytes_per_value, output_bpp) = match (bits_per_color, bits_per_pixel, color_space) {
            (1, 1, 3) => {
                let expected = u64::from(width.div_ceil(8));
                if u64::from(bytes_per_line) != expected {
                    return Err(Error::new(
                        ErrorCode::EInvalidDocument,
                        "PWG BytesPerLine mismatch for 1-bit black",
                    ));
                }
                (1u64, 1u8)
            }
            (8, 8, 18) => {
                if bytes_per_line != width {
                    return Err(Error::new(
                        ErrorCode::EInvalidDocument,
                        "PWG BytesPerLine mismatch for 8-bit sgray",
                    ));
                }
                (1, 8)
            }
            (8, 24, 19) => {
                let expected = u64::from(width) * 3;
                if u64::from(bytes_per_line) != expected {
                    return Err(Error::new(
                        ErrorCode::EInvalidDocument,
                        "PWG BytesPerLine mismatch for 24-bit srgb",
                    ));
                }
                (3, 24)
            }
            _ => {
                return Err(Error::new(
                    ErrorCode::EUnsupportedFormat,
                    format!(
                        "PWG bits_per_color={bits_per_color} bits_per_pixel={bits_per_pixel} color_space={color_space}"
                    ),
                ));
            }
        };

        if color_order != 0 {
            return Err(Error::new(
                ErrorCode::EUnsupportedFormat,
                format!("PWG color order {color_order}"),
            ));
        }

        let pixel_count = u64::from(width) * u64::from(height);
        if pixel_count * bytes_per_value > self.limits.max_bytes {
            return Err(Error::new(
                ErrorCode::EDocumentTooLarge,
                "PWG page exceeds byte limit",
            ));
        }

        let plausible = |v: u32| (1..=4800).contains(&v);
        let dpi = if resolution_x == 0 || resolution_y == 0 {
            Dpi::square(203)
        } else if plausible(resolution_x) && plausible(resolution_y) {
            Dpi {
                x: resolution_x as u16,
                y: resolution_y as u16,
            }
        } else {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!("PWG implausible resolution {resolution_x}x{resolution_y}"),
            ));
        };

        self.page_index += 1;
        self.current_page = Some(PageState {
            width,
            height,
            dpi,
            bpp: output_bpp,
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
            .ok_or_else(|| Error::new(ErrorCode::EInternal, "PWG no active page"))
    }

    fn state_mut(&mut self) -> &mut PageState {
        self.current_page
            .as_mut()
            .expect("PWG active page must exist here")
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

        let width = width as usize;
        let mut row = vec![255u8; width];
        let mut written_pixels = 0usize;
        let repeat = self.read_u8()?;
        self.state_mut().line_repeat = u32::from(repeat);

        while written_pixels < width {
            let ctrl = self.read_u8()?;
            match ctrl {
                0..=127 => {
                    let count = (ctrl as usize) + 1;
                    let value = read_color_value(&mut self.cursor, bpp)?;
                    write_repeated(&mut row, written_pixels, width, &value, bpp, count);
                    written_pixels += pixels_for_value(bpp) * count;
                }
                128 => {
                    // Fill rest with white (already filled).
                    written_pixels = width;
                }
                129..=255 => {
                    let count = (257 - ctrl as u16) as usize;
                    for _ in 0..count {
                        let value = read_color_value(&mut self.cursor, bpp)?;
                        write_value(&mut row, written_pixels, width, &value, bpp);
                        written_pixels += pixels_for_value(bpp);
                    }
                }
            }
        }

        self.state_mut().row_buffer = row;
        Ok(())
    }
}

fn read_color_value(cursor: &mut Cursor<Vec<u8>>, bpp: u8) -> Result<Vec<u8>, Error> {
    let len = match bpp {
        1 => 1,
        8 => 1,
        24 => 3,
        _ => unreachable!(),
    };
    let mut value = vec![0u8; len];
    cursor
        .read_exact(&mut value)
        .map_err(|e| Error::new(ErrorCode::EInvalidDocument, format!("PWG read value: {e}")))?;
    Ok(value)
}

fn pixels_for_value(bpp: u8) -> usize {
    match bpp {
        1 => 8,
        8 | 24 => 1,
        _ => unreachable!(),
    }
}

fn write_value(row: &mut [u8], start: usize, width: usize, value: &[u8], bpp: u8) {
    match bpp {
        1 => {
            let byte = value[0];
            for bit in 0..8 {
                if start + bit >= width {
                    break;
                }
                // 1 = black dot, 0 = white.
                row[start + bit] = if (byte >> (7 - bit)) & 1 == 1 { 0 } else { 255 };
            }
        }
        8 => {
            row[start] = value[0];
        }
        24 => {
            let [r, g, b] = [value[0], value[1], value[2]];
            let y = 0.299 * f64::from(r) + 0.587 * f64::from(g) + 0.114 * f64::from(b);
            row[start] = y as u8;
        }
        _ => unreachable!(),
    }
}

fn write_repeated(row: &mut [u8], start: usize, width: usize, value: &[u8], bpp: u8, count: usize) {
    for i in 0..count {
        let pos = start + i * pixels_for_value(bpp);
        if pos >= width {
            break;
        }
        write_value(row, pos, width, value, bpp);
    }
}

impl GraySource for PwgSource {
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
                .ok_or_else(|| Error::new(ErrorCode::EInternal, "PWG no active page"))?;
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
                .expect("PWG active page must exist here")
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

    #[test]
    #[allow(clippy::unwrap_used)]
    fn decodes_pwg_sgray8() {
        let data = include_bytes!("../../../tests/fixtures/inputs/sgray8_300dpi_2x1in.pwg");
        let limits = Limits::default();
        let mut src = PwgSource::open(data.as_slice(), limits).unwrap();
        let page = src.next_page().unwrap().unwrap();
        assert_eq!(page.width_px, 600);
        assert_eq!(page.height_px, 300);
        let mut buf = Vec::new();
        let band = src.next_band(300, &mut buf).unwrap().unwrap();
        assert_eq!(band.rows, 300);
        assert_eq!(buf.len(), 600 * 300);
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn decodes_pwg_black1() {
        let data = include_bytes!("../../../tests/fixtures/inputs/black1_203dpi_2x1in.pwg");
        let limits = Limits::default();
        let mut src = PwgSource::open(data.as_slice(), limits).unwrap();
        let page = src.next_page().unwrap().unwrap();
        assert_eq!(page.width_px, 406);
        assert_eq!(page.height_px, 203);
        let mut buf = Vec::new();
        let band = src.next_band(203, &mut buf).unwrap().unwrap();
        assert_eq!(band.rows, 203);
        assert_eq!(buf.len(), 406 * 203);
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn rejects_oversized_pwg() {
        let data = include_bytes!("../../../tests/fixtures/inputs/hostile/huge_dimensions.pwg");
        let limits = Limits::default();
        let mut src = PwgSource::open(data.as_slice(), limits).unwrap();
        assert!(src.next_page().is_err());
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn enforces_max_pages() {
        let page = include_bytes!("../../../tests/fixtures/inputs/sgray8_300dpi_2x1in.pwg");
        let mut data = Vec::new();
        data.extend_from_slice(page);
        data.extend_from_slice(page);
        let limits = Limits {
            max_pages: 1,
            ..Limits::default()
        };
        let mut src = PwgSource::open(data.as_slice(), limits).unwrap();
        let mut buf = Vec::new();
        src.next_page().unwrap();
        while src.next_band(64, &mut buf).unwrap().is_some() {}
        assert!(src.next_page().is_err());
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn rejects_truncated_pwg() {
        let data = include_bytes!("../../../tests/fixtures/inputs/hostile/truncated.pwg");
        let limits = Limits::default();
        let mut src = PwgSource::open(data.as_slice(), limits).unwrap();
        let mut buf = Vec::new();
        let result = (|| {
            src.next_page()?;
            while src.next_band(64, &mut buf)?.is_some() {}
            Ok::<(), Error>(())
        })();
        assert!(result.is_err());
    }
}
