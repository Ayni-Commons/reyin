//! The per-job Brother P-touch raster encoder: page framing, head-line raster
//! commands, copies and PackBits compression.
//!
//! Brother has no native copy count in raster mode, so each page is emitted
//! `copies` times: bands are encoded into a per-page row buffer in
//! [`JobEncoder::band`] and the full page (header + rows + terminator) is
//! written from [`JobEncoder::end_page`].

use reyin_model::options::{LabelMode, MediaTracking};
use reyin_model::raster::{JobSetup, PageSetup, RasterBand};
use reyin_model::{Error, ErrorCode};

use crate::DriverOptions;
use crate::media::{MEDIA_TYPE_LAMINATED, MediaInfo, line_is_blank, media_info, place_row};
use crate::packbits::pack_bits;

/// `ESC i z` n1 "media information valid" flags: type, width and length.
/// **Verify** against the raster reference (docs/standards/brother-raster.md).
const VALID_FLAGS: u8 = 0x07;
/// Feed margin for die-cut labels, in dots (3 mm at 300 dpi).
const DIE_CUT_MARGIN_DOTS: u16 = 35;
/// Largest die-cut label length, in millimetres: the `ESC i z` length byte
/// is one byte, so longer die-cut media cannot be framed.
const MAX_DIE_CUT_LENGTH_MM: i32 = 255;
/// Largest `ESC i A` cut-every count (the field is one byte).
pub(crate) const MAX_CUT_EVERY: u32 = 255;
/// Sanity cap on the copy count. Brother raster mode has no native copy
/// count, so each copy re-sends the full page; core is expected to bound
/// copy counts and anything above this is rejected as a driver limit.
pub(crate) const MAX_COPIES: u32 = 99_999;
/// Largest raster line count per page this encoder accepts (`ESC i z`
/// n5–n8). Longer pages are rejected before buffering.
pub(crate) const MAX_RASTER_LINES: u32 = 32_768;

/// Per-job encoder state (see `Driver::new_job`).
pub(crate) struct BrotherPtJobEncoder {
    head_bytes: usize,
    supports_compression: bool,
    supports_600dpi: bool,
    has_cutter: bool,
    feed_margin_dots: u16,
    invalidate_bytes: usize,
    copies: u32,
    /// Page and copies model behind `physical_labels` (DRV-9).
    labels: reyin_model::driver::LabelCounter,
    page: Option<PageState>,
}

/// Buffered state for the page under construction.
struct PageState {
    media: MediaInfo,
    /// Vertical repeat per band row (2 at 300×600 dpi, else 1).
    repeat: u32,
    /// Encoded raster line commands (`g`/`Z`) for one copy.
    rows: Vec<u8>,
    /// Raster lines buffered so far (after 600 dpi duplication).
    lines: u32,
    /// Vertical cursor in `dpi.y` dot units: rows below this were emitted.
    cursor: u32,
    /// One reusable head line.
    line: Vec<u8>,
}

impl BrotherPtJobEncoder {
    pub(crate) fn new(
        setup: &JobSetup,
        options: &DriverOptions,
        has_cutter: bool,
    ) -> Result<Self, Error> {
        if setup.copies > MAX_COPIES {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!(
                    "copy count {} exceeds the {}-copy limit",
                    setup.copies, MAX_COPIES
                ),
            ));
        }
        Ok(Self {
            head_bytes: options.head_bytes,
            supports_compression: options.supports_compression,
            supports_600dpi: options.supports_600dpi,
            has_cutter,
            feed_margin_dots: options.feed_margin_dots,
            invalidate_bytes: options.invalidate_bytes,
            copies: setup.copies.max(1),
            labels: reyin_model::driver::LabelCounter::new(setup.copies),
            page: None,
        })
    }

    /// Vertical repeat per band row: at 300×600 dpi each row is sent twice.
    fn row_repeat(&self, dpi_y: u16) -> Result<u32, Error> {
        match dpi_y {
            180 => Ok(1),
            300 => Ok(1),
            600 if self.supports_600dpi => Ok(2),
            other => Err(Error::new(
                ErrorCode::EUnsupportedOption,
                format!("unsupported vertical resolution {other} dpi"),
            )),
        }
    }

    /// Append the current `state.line`, `repeat` times.
    fn emit_line(&mut self, state: &mut PageState) -> Result<(), Error> {
        for _ in 0..state.repeat {
            if state.lines >= MAX_RASTER_LINES {
                return Err(Error::new(
                    ErrorCode::EDocumentTooLarge,
                    format!("page exceeds {MAX_RASTER_LINES} raster lines"),
                ));
            }
            if line_is_blank(&state.line, (self.head_bytes * 8) as u32) {
                state.rows.push(0x5A); // Z: all-white line
            } else {
                let data: Vec<u8> = if self.supports_compression {
                    // In `M 02` mode every row is valid PackBits written by the driver,
                    // so no value byte is ever read as a run header. A line that does
                    // not shrink becomes one literal run: header, then the line.
                    let packed = pack_bits(&state.line);
                    if packed.len() < self.head_bytes {
                        packed
                    } else {
                        literal_run(&state.line)
                    }
                } else {
                    state.line.clone()
                };
                // G n1 n2 d1..dk, length little-endian (P-touch raster line).
                state.rows.push(b'G');
                state
                    .rows
                    .extend_from_slice(&(data.len() as u16).to_le_bytes());
                state.rows.extend_from_slice(&data);
            }
            state.lines += 1;
        }
        Ok(())
    }

    /// Write one full page: `ESC i z` header, mode commands, buffered rows,
    /// and the page terminator (`FF`, or `^Z` for the very last copy).
    fn write_page_copy(&self, page: &PageSetup, state: &PageState, last: bool, out: &mut Vec<u8>) {
        let opts = &page.options;
        let continuous = opts.media_tracking == MediaTracking::Continuous;
        let auto_cut =
            opts.cut_every.is_some() || (self.has_cutter && opts.label_mode == LabelMode::Cutter);

        // ESC i z: print information. begin_page rejects die-cut lengths
        // above 255 mm, so this rounded length always fits the one-byte field.
        let length_mm = match (continuous, opts.media_size.length) {
            (true, _) => 0,
            (false, Some(length)) => (length.0.saturating_add(500) / 1000) as u8,
            (false, None) => 0,
        };
        out.extend_from_slice(b"\x1Biz");
        out.push(VALID_FLAGS);
        out.push(MEDIA_TYPE_LAMINATED);
        out.push(state.media.width_mm as u8);
        out.push(length_mm);
        out.extend_from_slice(&state.lines.to_le_bytes());
        out.push(u8::from(page.index > 0));
        out.push(0);

        // ESC i M: various mode (bit 6 = auto cut).
        out.extend_from_slice(b"\x1BiM");
        out.push(u8::from(auto_cut) << 6);

        // ESC i A: cut every N labels.
        if auto_cut && let Some(cut_every) = opts.cut_every {
            out.extend_from_slice(b"\x1BiA");
            out.push(cut_every.clamp(1, MAX_CUT_EVERY) as u8);
        }

        // ESC i K: expanded mode (bit 3 = cut at end, bit 6 = high resolution).
        let mut expanded = 0u8;
        if auto_cut {
            expanded |= 0x08;
        }
        if page.dpi.y == 600 {
            expanded |= 0x40;
        }
        out.extend_from_slice(b"\x1BiK");
        out.push(expanded);

        // ESC i d: feed margin, in dots.
        let margin = if continuous {
            self.feed_margin_dots
        } else {
            DIE_CUT_MARGIN_DOTS
        };
        out.extend_from_slice(b"\x1Bid");
        out.extend_from_slice(&margin.to_le_bytes());

        // M 02: enable TIFF PackBits compression.
        if self.supports_compression {
            out.extend_from_slice(b"M\x02");
        }

        out.extend_from_slice(&state.rows);
        out.push(if last { 0x1A } else { 0x0C });
    }
}

impl reyin_model::driver::JobEncoder for BrotherPtJobEncoder {
    fn physical_labels(&self) -> reyin_model::driver::PhysicalLabels {
        self.labels.total()
    }

    fn physical_labels_for(&self, pages: u32) -> reyin_model::driver::PhysicalLabels {
        self.labels.labels_for(pages)
    }

    fn begin_job(&mut self, out: &mut Vec<u8>) -> Result<(), Error> {
        // Invalidate partial commands, reset mode settings, raster mode.
        out.resize(out.len() + self.invalidate_bytes, 0);
        out.extend_from_slice(b"\x1B@\x1Bia\x01");
        Ok(())
    }

    fn begin_page(&mut self, page: &PageSetup, _out: &mut Vec<u8>) -> Result<(), Error> {
        self.labels.page();
        if self.page.is_some() {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                "begin_page called while a page is still open",
            ));
        }
        let repeat = self.row_repeat(page.dpi.y)?;
        let opts = &page.options;
        let width_mm = (opts.media_size.width.0.saturating_add(500) / 1000) as u16;
        if opts.media_tracking != MediaTracking::Continuous
            && let Some(length) = opts.media_size.length
            && length.0.saturating_add(500) / 1000 > MAX_DIE_CUT_LENGTH_MM
        {
            return Err(Error::new(
                ErrorCode::EUnsupportedOption,
                format!(
                    "die-cut label length {} mm exceeds the {} mm limit of the ESC i z length byte",
                    length.0.saturating_add(500) / 1000,
                    MAX_DIE_CUT_LENGTH_MM
                ),
            ));
        }
        if let Some(cut_every) = opts.cut_every
            && cut_every > MAX_CUT_EVERY
        {
            return Err(Error::new(
                ErrorCode::EUnsupportedOption,
                format!("cut_every {cut_every} exceeds the {MAX_CUT_EVERY}-label limit"),
            ));
        }
        let head_dots = (self.head_bytes * 8) as u32;
        let Some(media) = media_info(width_mm, head_dots) else {
            return Err(Error::new(
                ErrorCode::EUnsupportedOption,
                format!("no printable-area data for {width_mm} mm media on a {head_dots}-dot head"),
            ));
        };
        if page.width.0 > media.printable_dots {
            return Err(Error::new(
                ErrorCode::EUnsupportedOption,
                format!(
                    "page width {} dots exceeds the {} printable dots of {} mm media",
                    page.width.0, media.printable_dots, width_mm
                ),
            ));
        }
        page.length
            .0
            .checked_mul(repeat)
            .filter(|&lines| lines <= MAX_RASTER_LINES)
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::EDocumentTooLarge,
                    format!(
                        "page length {} dots exceeds {MAX_RASTER_LINES} raster lines",
                        page.length.0
                    ),
                )
            })?;
        self.page = Some(PageState {
            media,
            repeat,
            rows: Vec::new(),
            lines: 0,
            cursor: 0,
            line: vec![0; self.head_bytes],
        });
        Ok(())
    }

    fn band(&mut self, band: &RasterBand<'_>, _out: &mut Vec<u8>) -> Result<(), Error> {
        band.validate()?;
        if band.width == 0 {
            return Ok(());
        }
        let Some(current) = self.page.as_ref() else {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                "band outside a page",
            ));
        };
        if band.width > current.media.printable_dots {
            let media = current.media;
            return Err(Error::new(
                ErrorCode::EUnsupportedOption,
                format!(
                    "band width {} dots exceeds the {} printable dots of {} mm media",
                    band.width, media.printable_dots, media.width_mm
                ),
            ));
        }
        let mut state = self.page.take().expect("page present");
        let cursor = state.cursor;
        let band_y = band.y;
        if band.y < cursor {
            self.page = Some(state);
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!(
                    "overlapping band at row {band_y} after {cursor} rows were already emitted"
                ),
            ));
        }
        // Fill the gap between the cursor and the band with blank lines,
        // then encode the band rows. The page state is always restored, also
        // on error, so `end_page` behaves the same after any band failure.
        let result = (|| {
            while state.cursor < band.y {
                state.line.fill(0);
                self.emit_line(&mut state)?;
                state.cursor += 1;
            }
            let stride = RasterBand::min_stride(band.width);
            for i in 0..band.rows {
                let start = i as usize * band.stride;
                let row = &band.data[start..start + stride];
                place_row(&mut state.line, row, band.width, &state.media);
                self.emit_line(&mut state)?;
                state.cursor += 1;
            }
            Ok(())
        })();
        self.page = Some(state);
        result
    }

    fn end_page(&mut self, page: &PageSetup, out: &mut Vec<u8>) -> Result<(), Error> {
        let Some(state) = self.page.take() else {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                "end_page without begin_page",
            ));
        };
        let expected = page.length.0.saturating_mul(state.repeat);
        if expected != 0 && state.lines != expected {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!(
                    "page length {} dots but {} raster lines were supplied",
                    page.length.0, state.lines
                ),
            ));
        }
        for copy in 0..self.copies {
            self.write_page_copy(page, &state, page.last && copy == self.copies - 1, out);
        }
        Ok(())
    }

    fn end_job(&mut self, _out: &mut Vec<u8>) -> Result<(), Error> {
        if self.page.is_some() {
            return Err(Error::new(
                ErrorCode::EInternal,
                "end_job with an open page",
            ));
        }
        Ok(())
    }
}

/// One PackBits literal run holding `line` (at most 128 bytes): header `len - 1`, then the
/// bytes. The head line is at most 16 bytes, so the run is at most 17 bytes.
fn literal_run(line: &[u8]) -> Vec<u8> {
    debug_assert!(!line.is_empty() && line.len() <= 128);
    let mut out = Vec::with_capacity(line.len() + 1);
    out.push((line.len() - 1) as u8);
    out.extend_from_slice(line);
    out
}
