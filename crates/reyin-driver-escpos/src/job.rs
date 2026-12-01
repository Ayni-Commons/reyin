//! The per-job ESC/POS encoder: page framing, `GS v 0` / `GS ( L` raster
//! bands with splitting and gap fill, label feed / receipt cut, Phomemo setup.

use reyin_model::device::DarknessRange;
use reyin_model::driver::RawScope;
use reyin_model::options::MediaTracking;
use reyin_model::raster::{JobSetup, PageSetup, RasterBand};
use reyin_model::{Error, ErrorCode};

use crate::{Cut, DriverOptions, RasterCommand, Variant};

/// Phomemo media-type bytes (`1F 11 {type}`; **Verify** against a lab M110).
mod media_type {
    pub(crate) const GAP: u8 = 0x0A;
    pub(crate) const CONTINUOUS: u8 = 0x0B;
    pub(crate) const MARK: u8 = 0x26;
}

/// Per-job encoder state (see `Driver::new_job`).
pub(crate) struct EscPosJobEncoder {
    /// The raw allow-list for this printer's profile (`Driver::raw_filter(profile)`),
    /// the encoder's last line of defence; `None` refuses raw (fail closed).
    raw_filter: Option<reyin_model::driver::RawFilter>,
    options: DriverOptions,
    darkness: DarknessRange,
    /// The profile can sense label starts (gap or mark sensor).
    label_media: bool,
    /// The profile declares a cutter.
    has_cutter: bool,
    /// Page width in dots; every band of a page must match it.
    page_width: Option<u32>,
    /// Page length in dots; bands must not extend past it.
    page_length: u32,
    /// Rows emitted so far this page (bands must be contiguous in `y`).
    rows_emitted: u32,
    /// Whether the last page was label media (Phomemo end-of-job differs).
    last_page_was_label: bool,
    /// True between `begin_page` and `end_page`: a raw payload is then a fragment.
    page_open: bool,
    /// Page and copies model behind `physical_labels` (DRV-9).
    labels: reyin_model::driver::LabelCounter,
}

impl EscPosJobEncoder {
    /// Run the profile's raw filter over `data` (refused when the driver gave none).
    fn check_raw(&self, scope: RawScope, data: &[u8]) -> Result<(), Error> {
        let filter = self
            .raw_filter
            .ok_or_else(|| Error::unsupported("raw printer commands"))?;
        filter(scope, data)?;
        Ok(())
    }

    /// Use the profile's raw filter for every raw payload.
    pub(crate) fn with_raw_filter(
        mut self,
        filter: Option<reyin_model::driver::RawFilter>,
    ) -> Self {
        self.raw_filter = filter;
        self
    }

    pub(crate) fn new(
        options: DriverOptions,
        _setup: &JobSetup,
        darkness: DarknessRange,
        label_media: bool,
        has_cutter: bool,
    ) -> Self {
        Self {
            raw_filter: None,
            options,
            darkness,
            label_media,
            has_cutter,
            page_width: None,
            page_length: 0,
            rows_emitted: 0,
            labels: reyin_model::driver::LabelCounter::new(1),
            last_page_was_label: false,
            page_open: false,
        }
    }

    /// Emit `rows` rows of `data` (already packed, `stride` bytes per row) as
    /// one or more raster images of at most `max_band_rows` rows each.
    fn emit_rows(&self, width: u32, rows: u32, data: &[u8], out: &mut Vec<u8>) {
        let stride = RasterBand::min_stride(width);
        let max_rows = self.options.max_band_rows.max(1);
        let mut start = 0u32;
        while start < rows {
            let mut chunk = (rows - start).min(max_rows);
            if self.options.raster_command == RasterCommand::GsL {
                // The `GS ( L` payload length field is 16-bit; a chunk whose
                // 6-byte header + raster exceeds it would truncate the length
                // and desync the printer. Split such chunks further (the extra
                // split prints identically) instead of emitting corrupt bytes.
                chunk = chunk
                    .min(((u16::MAX - 6) as usize / stride.max(1)) as u32)
                    .max(1);
            }
            let begin = start as usize * stride;
            let end = begin + chunk as usize * stride;
            match self.options.raster_command {
                RasterCommand::GsV0 => {
                    // GS v 0 m xL xH yL yH d…, m = 0 (normal), 1 = black.
                    out.extend_from_slice(&[0x1D, 0x76, 0x30, 0]);
                    out.extend_from_slice(&(stride as u16).to_le_bytes());
                    out.extend_from_slice(&(chunk as u16).to_le_bytes());
                    out.extend_from_slice(&data[begin..end]);
                }
                RasterCommand::GsL => {
                    // GS ( L pL pH m fn xL xH yL yH d…: function 112 stores
                    // the image; function 50 prints it. Buffering printers
                    // accept this form where a raw `GS v 0` stream overflows.
                    let payload = 6 + (end - begin);
                    out.extend_from_slice(&[0x1D, 0x28, 0x4C]);
                    out.extend_from_slice(&(payload as u16).to_le_bytes());
                    out.extend_from_slice(&[0x30, 0x70]);
                    out.extend_from_slice(&(stride as u16).to_le_bytes());
                    out.extend_from_slice(&(chunk as u16).to_le_bytes());
                    out.extend_from_slice(&data[begin..end]);
                    // GS ( L 02 00 30 32: print the stored graphics.
                    out.extend_from_slice(&[0x1D, 0x28, 0x4C, 0x02, 0x00, 0x30, 0x32]);
                }
            }
            start += chunk;
        }
    }
}

impl reyin_model::driver::JobEncoder for EscPosJobEncoder {
    fn physical_labels(&self) -> reyin_model::driver::PhysicalLabels {
        self.labels.total()
    }

    fn physical_labels_for(&self, pages: u32) -> reyin_model::driver::PhysicalLabels {
        self.labels.labels_for(pages)
    }

    fn begin_job(&mut self, out: &mut Vec<u8>) -> Result<(), Error> {
        // ESC @: initialize, once per job.
        out.extend_from_slice(&[0x1B, 0x40]);
        Ok(())
    }

    fn begin_page(&mut self, page: &PageSetup, out: &mut Vec<u8>) -> Result<(), Error> {
        self.labels.page();
        if page.width.0 > crate::MAX_DOTS || page.length.0 > crate::MAX_DOTS {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!(
                    "page dimensions {}x{} exceed {} dots",
                    page.width.0,
                    page.length.0,
                    crate::MAX_DOTS
                ),
            ));
        }
        self.page_width = None;
        self.page_length = page.length.0;
        self.rows_emitted = 0;
        self.page_open = true;
        if self.options.variant == Variant::Phomemo {
            // Vendor setup before the raster (observed sequence: speed,
            // density, media type; the speed command is omitted until its byte
            // range is verified on a lab M110 — see the crate spec).
            if self.options.phomemo_density {
                out.extend_from_slice(&[
                    0x1B,
                    b'N',
                    0x04,
                    self.options
                        .density_byte(page.options.darkness_pct, self.darkness),
                ]);
            }
            let media = match page.options.media_tracking {
                MediaTracking::Gap => media_type::GAP,
                MediaTracking::Continuous => media_type::CONTINUOUS,
                MediaTracking::Mark => media_type::MARK,
            };
            out.extend_from_slice(&[0x1F, 0x11, media]);
        }
        Ok(())
    }

    fn band(&mut self, band: &RasterBand<'_>, out: &mut Vec<u8>) -> Result<(), Error> {
        band.validate()?;
        if band.width == 0 {
            return Ok(());
        }
        // The first band of a page sets `page_width`, so it skips the width
        // cross-check below; without this bound a width past `MAX_DOTS`
        // (already enforced for pages in `begin_page`) would silently
        // truncate in the 16-bit `GS v 0` / `GS ( L` row-byte fields.
        if band.width > crate::MAX_DOTS {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!(
                    "band width {} exceeds the {}-dot page limit",
                    band.width,
                    crate::MAX_DOTS
                ),
            ));
        }
        if let Some(width) = self.page_width
            && width != band.width
        {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!(
                    "band width {} differs from the page width {width}",
                    band.width
                ),
            ));
        }
        // Bands print strictly top to bottom. A gap in `y` is printed as
        // blank rows (a receipt printer cannot seek backwards or forwards
        // without printing); an overlap cannot be represented at all.
        if band.y < self.rows_emitted {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!(
                    "band at row {} overlaps rows already emitted ({})",
                    band.y, self.rows_emitted
                ),
            ));
        }
        // Bands come from document geometry (untrusted input): bound them
        // against the page before the gap fill, which would otherwise
        // allocate `band.y * stride` blank bytes for a `y` near `u32::MAX`.
        let band_end = band.y.checked_add(band.rows).ok_or_else(|| {
            Error::new(
                ErrorCode::EInvalidDocument,
                format!(
                    "band at row {} with {} rows overflows the page length",
                    band.y, band.rows
                ),
            )
        })?;
        if band_end > self.page_length {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!(
                    "band rows {}..{band_end} exceed the page length {}",
                    band.y, self.page_length
                ),
            ));
        }
        let stride = RasterBand::min_stride(band.width);
        let last_mask = if band.width.is_multiple_of(8) {
            u8::MAX
        } else {
            u8::MAX << (8 - band.width % 8)
        };
        // Pack each row to `stride` bytes with white (0) padding bits, as
        // `GS v 0` expects 1 = black.
        let mut packed = Vec::with_capacity(stride * band.rows as usize);
        for row in band.data.chunks_exact(band.stride) {
            let start = packed.len();
            packed.extend_from_slice(&row[..stride]);
            packed[start + stride - 1] &= last_mask;
        }
        if band.y > self.rows_emitted {
            let gap = band.y - self.rows_emitted;
            let blank = vec![0u8; gap as usize * stride];
            self.emit_rows(band.width, gap, &blank, out);
            self.rows_emitted += gap;
        }
        self.page_width = Some(band.width);
        self.emit_rows(band.width, band.rows, &packed, out);
        self.rows_emitted += band.rows;
        Ok(())
    }

    fn end_page(&mut self, page: &PageSetup, out: &mut Vec<u8>) -> Result<(), Error> {
        self.page_open = false;
        let label = self.label_media && page.options.media_tracking != MediaTracking::Continuous;
        self.last_page_was_label = label;
        if label {
            if self.options.variant == Variant::Phomemo {
                // Feed to the gap between labels.
                out.extend_from_slice(&[0x1F, 0xF0, 0x05, 0x00]);
            } else {
                // GS FF: feed to the next label start (label-capable models).
                out.extend_from_slice(&[0x1D, 0x0C]);
            }
        } else {
            // Receipt / continuous: ESC J always ends the page (a 0-dot feed
            // is a no-op that flushes the buffer on Epson-baseline printers),
            // then cut when a cutter exists.
            out.extend_from_slice(&[0x1B, 0x4A, self.options.feed_after_dots as u8]);
            if self.has_cutter {
                match self.options.cut {
                    Cut::None => {}
                    // GS V m: 0 full cut, 1 partial cut.
                    Cut::Full => out.extend_from_slice(&[0x1D, 0x56, 0x00]),
                    Cut::Partial => out.extend_from_slice(&[0x1D, 0x56, 0x01]),
                }
            }
        }
        Ok(())
    }

    fn end_job(&mut self, out: &mut Vec<u8>) -> Result<(), Error> {
        // Phomemo ends a receipt-style job with its own marker; label jobs
        // already fed to the gap at the last page end.
        if self.options.variant == Variant::Phomemo && !self.last_page_was_label {
            out.extend_from_slice(&[0x1F, 0xF0, 0x03, 0x00]);
        }
        Ok(())
    }

    fn raw(&mut self, data: &[u8], out: &mut Vec<u8>) -> Result<(), Error> {
        self.labels.raw();
        // The allow-list runs whatever the page state: an element inside a page is a
        // fragment, anything else is a whole raw job. `out` is untouched on refusal.
        let scope = if self.page_open {
            RawScope::Element
        } else {
            RawScope::Job
        };
        self.check_raw(scope, data)?;
        out.extend_from_slice(data);
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use reyin_model::driver::Driver;
    use reyin_model::ids::JobId;
    use reyin_model::options::PrintOptions;
    use reyin_model::testing::test_profile;
    use reyin_model::units::{Dots, Um};

    use super::*;
    use crate::EscPosDriver;

    fn profile_with(driver_options: serde_json::Value) -> reyin_model::device::DeviceProfile {
        let mut profile = test_profile();
        profile.driver = "escpos".into();
        profile.driver_options = driver_options;
        profile
    }

    fn options(
        profile: &reyin_model::device::DeviceProfile,
        tracking: MediaTracking,
    ) -> reyin_model::options::ResolvedOptions {
        PrintOptions {
            media_size: Some(reyin_model::media::MediaSize {
                width: Um::from_mm(48),
                length: (tracking != MediaTracking::Continuous).then(|| Um::from_mm(16)),
            }),
            media_tracking: Some(tracking),
            ..Default::default()
        }
        .resolve(&EscPosDriver.capabilities(profile))
        .unwrap()
    }

    fn page(opts: &reyin_model::options::ResolvedOptions, width: u32, length: u32) -> PageSetup {
        PageSetup {
            index: 0,
            width: Dots(width),
            length: Dots(length),
            dpi: opts.resolution,
            options: opts.clone(),
            last: true,
        }
    }

    /// Encode one page of `bands` and return the bytes.
    fn encode(
        profile: &reyin_model::device::DeviceProfile,
        opts: &reyin_model::options::ResolvedOptions,
        width: u32,
        length: u32,
        bands: &[RasterBand<'_>],
        copies: u32,
    ) -> Vec<u8> {
        let setup = JobSetup {
            job: JobId::new(),
            options: opts.clone(),
            copies,
            pages: Some(1),
            title: "t".into(),
        };
        let mut encoder = EscPosDriver.new_job(profile, &setup).unwrap();
        let page = page(opts, width, length);
        let mut out = Vec::new();
        encoder.begin_job(&mut out).unwrap();
        encoder.begin_page(&page, &mut out).unwrap();
        for band in bands {
            encoder.band(band, &mut out).unwrap();
        }
        encoder.end_page(&page, &mut out).unwrap();
        encoder.end_job(&mut out).unwrap();
        out
    }

    #[test]
    fn generic_label_page_matches_the_spec_bytes() {
        let profile = profile_with(serde_json::json!({}));
        let opts = options(&profile, MediaTracking::Gap);
        // 8 dots wide, 1 row: MSB set.
        let band = RasterBand {
            y: 0,
            rows: 1,
            width: 8,
            stride: 1,
            data: &[0x80],
        };
        let out = encode(&profile, &opts, 8, 1, &[band], 1);
        assert_eq!(
            out,
            vec![
                0x1B, 0x40, // ESC @
                0x1D, 0x76, 0x30, 0, 1, 0, 1, 0, 0x80, // GS v 0
                0x1D, 0x0C, // GS FF
            ]
        );
    }

    #[test]
    fn phomemo_label_page_emits_vendor_setup() {
        let profile = profile_with(serde_json::json!({"variant": "phomemo"}));
        let opts = options(&profile, MediaTracking::Gap);
        let band = RasterBand {
            y: 0,
            rows: 1,
            width: 8,
            stride: 1,
            data: &[0x80],
        };
        let out = encode(&profile, &opts, 8, 1, &[band], 1);
        // ESC @, density (native 0..30 at 50 % = 15), gap media type, GS v 0,
        // feed to gap; end of job adds nothing for label media.
        assert_eq!(
            out,
            vec![
                0x1B, 0x40, //
                0x1B, b'N', 0x04, 15, //
                0x1F, 0x11, 0x0A, //
                0x1D, 0x76, 0x30, 0, 1, 0, 1, 0, 0x80, //
                0x1F, 0xF0, 0x05, 0x00,
            ]
        );

        let mut continuous = opts.clone();
        continuous.media_tracking = MediaTracking::Continuous;
        let out = encode(&profile, &continuous, 8, 1, &[band], 1);
        assert!(
            out.windows(3).any(|w| w == [0x1F, 0x11, 0x0B]),
            "{out:02X?}"
        );
        // Receipt-style Phomemo: no GS FF; end of job emits the job marker.
        assert!(!out.windows(2).any(|w| w == [0x1D, 0x0C]), "{out:02X?}");
        assert!(out.ends_with(&[0x1F, 0xF0, 0x03, 0x00]), "{out:02X?}");
    }

    #[test]
    fn receipt_page_feeds_and_cuts() {
        let mut profile = profile_with(serde_json::json!({
            "cut": "partial",
            "feed_after_dots": 24
        }));
        profile.features.insert(
            reyin_model::capabilities::Features::CUTTER
                | reyin_model::capabilities::Features::CONTINUOUS,
        );
        let opts = options(&profile, MediaTracking::Continuous);
        let band = RasterBand {
            y: 0,
            rows: 1,
            width: 8,
            stride: 1,
            data: &[0xFF],
        };
        let out = encode(&profile, &opts, 8, 1, &[band], 1);
        assert!(
            out.ends_with(&[0x1B, 0x4A, 24, 0x1D, 0x56, 0x01]),
            "{out:02X?}"
        );

        // No cutter feature: no cut command even when the profile asks.
        let profile = profile_with(serde_json::json!({"cut": "full"}));
        let opts = options(&profile, MediaTracking::Gap);
        let out = encode(&profile, &opts, 8, 1, &[band], 1);
        assert!(!out.windows(2).any(|w| w == [0x1D, 0x56]), "{out:02X?}");

        // A receipt page with no feed and no cut still ends with ESC J 0
        // (a no-op feed; without it the page has no terminator at all).
        let mut profile = profile_with(serde_json::json!({}));
        profile.features |= reyin_model::capabilities::Features::CONTINUOUS;
        let opts = options(&profile, MediaTracking::Continuous);
        let out = encode(&profile, &opts, 8, 1, &[band], 1);
        assert!(out.ends_with(&[0x1B, 0x4A, 0x00]), "{out:02X?}");
        assert!(!out.windows(2).any(|w| w == [0x1D, 0x56]), "{out:02X?}");
    }

    #[test]
    fn bands_split_at_max_band_rows() {
        let profile = profile_with(serde_json::json!({"max_band_rows": 10}));
        let opts = options(&profile, MediaTracking::Gap);
        let data = [0xFFu8; 25]; // 25 rows, 8 dots wide
        let band = RasterBand {
            y: 0,
            rows: 25,
            width: 8,
            stride: 1,
            data: &data,
        };
        let out = encode(&profile, &opts, 8, 25, &[band], 1);
        // Three GS v 0 images: 10 + 10 + 5 rows, one byte per row.
        let positions: Vec<usize> = out
            .windows(4)
            .enumerate()
            .filter(|(_, w)| **w == [0x1D, 0x76, 0x30, 0])
            .map(|(i, _)| i)
            .collect();
        assert_eq!(positions.len(), 3, "{out:02X?}");
        let heights: Vec<u16> = positions
            .iter()
            .map(|&p| u16::from_le_bytes([out[p + 6], out[p + 7]]))
            .collect();
        assert_eq!(heights, [10, 10, 5], "{out:02X?}");
        assert!(
            positions.iter().all(|&p| out[p + 4] == 1),
            "one byte per row"
        );
    }

    #[test]
    fn gs_l_mode_stores_and_prints() {
        let profile = profile_with(serde_json::json!({"raster_command": "gs-l"}));
        let opts = options(&profile, MediaTracking::Gap);
        let band = RasterBand {
            y: 0,
            rows: 1,
            width: 8,
            stride: 1,
            data: &[0x80],
        };
        let out = encode(&profile, &opts, 8, 1, &[band], 1);
        assert_eq!(
            out,
            vec![
                0x1B, 0x40, //
                0x1D, 0x28, 0x4C, 0x07, 0x00, 0x30, 0x70, 1, 0, 1, 0, 0x80, // store
                0x1D, 0x28, 0x4C, 0x02, 0x00, 0x30, 0x32, // print
                0x1D, 0x0C, // GS FF
            ]
        );
    }

    #[test]
    fn gs_l_chunks_never_exceed_the_16_bit_payload() {
        let profile = profile_with(serde_json::json!({"raster_command": "gs-l"}));
        let opts = options(&profile, MediaTracking::Gap);
        // 2056 dots = 257 bytes/row; 255 rows would need a 6 + 257*255 =
        // 65541-byte payload, past the 16-bit length field. The encoder must
        // split further (254 + 1 rows) and the length field must always match
        // the data that follows it.
        let width = 2056u32;
        let stride = RasterBand::min_stride(width);
        assert_eq!(stride, 257);
        let rows = 255u32;
        let data = vec![0xFFu8; rows as usize * stride];
        let band = RasterBand {
            y: 0,
            rows,
            width,
            stride,
            data: &data,
        };
        let out = encode(&profile, &opts, width, rows, &[band], 1);
        let mut pos = 0;
        let mut stores = 0;
        while let Some(rel) = out[pos..].windows(3).position(|w| w == [0x1D, 0x28, 0x4C]) {
            let p = pos + rel;
            let payload = u16::from_le_bytes([out[p + 3], out[p + 4]]) as usize;
            match &out[p + 5..p + 7] {
                [0x30, 0x70] => {
                    // Function 112 (store): payload = 6 + x*y, then the data.
                    let x = u16::from_le_bytes([out[p + 7], out[p + 8]]) as usize;
                    let y = u16::from_le_bytes([out[p + 9], out[p + 10]]) as usize;
                    assert_eq!(payload, 6 + x * y, "length field must match data");
                    assert!(x * y <= u16::MAX as usize - 6, "payload must fit u16");
                    stores += 1;
                    pos = p + 5 + payload;
                }
                [0x30, 0x32] => {
                    // Function 50 (print): fixed 2-byte payload.
                    pos = p + 7;
                }
                other => panic!("unexpected GS ( L function bytes {other:02X?}"),
            }
        }
        assert_eq!(stores, 2, "254 + 1 row chunks: {out:02X?}");
    }

    #[test]
    fn bands_beyond_the_page_length_are_rejected() {
        let profile = profile_with(serde_json::json!({}));
        let opts = options(&profile, MediaTracking::Gap);
        let setup = JobSetup {
            job: JobId::new(),
            options: opts.clone(),
            copies: 1,
            pages: Some(1),
            title: "t".into(),
        };
        let mut encoder = EscPosDriver.new_job(&profile, &setup).unwrap();
        encoder
            .begin_page(&page(&opts, 8, 16), &mut Vec::new())
            .unwrap();
        // y + rows overflowing u32 outright (rejected before any arithmetic
        // on the gap-fill path).
        let overflowing = RasterBand {
            y: u32::MAX - 3,
            rows: 8,
            width: 8,
            stride: 1,
            data: &[0xFF; 8],
        };
        let error = encoder.band(&overflowing, &mut Vec::new()).unwrap_err();
        assert_eq!(error.code, ErrorCode::EInvalidDocument);
        // Past the page but not overflowing: previously this allocated a
        // (u32::MAX-ish) blank buffer; now it is rejected up front.
        let past_end = RasterBand {
            y: 12,
            rows: 8,
            width: 8,
            stride: 1,
            data: &[0xFF; 8],
        };
        let error = encoder.band(&past_end, &mut Vec::new()).unwrap_err();
        assert_eq!(error.code, ErrorCode::EInvalidDocument);
        // A gap within the page is fine and fills blanks as before.
        let tail = RasterBand {
            y: 8,
            rows: 8,
            width: 8,
            stride: 1,
            data: &[0xFF; 8],
        };
        encoder.band(&tail, &mut Vec::new()).unwrap();
    }

    #[test]
    fn first_band_wider_than_the_page_limit_is_rejected() {
        let profile = profile_with(serde_json::json!({}));
        let opts = options(&profile, MediaTracking::Gap);
        let setup = JobSetup {
            job: JobId::new(),
            options: opts.clone(),
            copies: 1,
            pages: Some(1),
            title: "t".into(),
        };
        let mut encoder = EscPosDriver.new_job(&profile, &setup).unwrap();
        encoder
            .begin_page(&page(&opts, crate::MAX_DOTS, 1), &mut Vec::new())
            .unwrap();
        // 8193 dots = 1025 row bytes; the first band would set `page_width`
        // and its 16-bit wire field would truncate (printer desync). It must
        // be rejected before anything is written for it.
        let stride = RasterBand::min_stride(crate::MAX_DOTS + 1);
        assert_eq!(stride, 1025);
        let data = vec![0xFFu8; stride];
        let too_wide = RasterBand {
            y: 0,
            rows: 1,
            width: crate::MAX_DOTS + 1,
            stride,
            data: &data,
        };
        let mut out = Vec::new();
        let error = encoder.band(&too_wide, &mut out).unwrap_err();
        assert_eq!(error.code, ErrorCode::EInvalidDocument);
        assert!(out.is_empty(), "nothing may be written for a rejected band");

        // A first band at exactly the page limit is fine and prints.
        let stride = RasterBand::min_stride(crate::MAX_DOTS);
        let data = vec![0xFFu8; stride];
        let exact = RasterBand {
            y: 0,
            rows: 1,
            width: crate::MAX_DOTS,
            stride,
            data: &data,
        };
        encoder.band(&exact, &mut Vec::new()).unwrap();
    }

    #[test]
    fn band_gaps_print_blank_rows() {
        let profile = profile_with(serde_json::json!({}));
        let opts = options(&profile, MediaTracking::Gap);
        let first = [0xFFu8; 8];
        let second = [0x0Fu8; 8];
        let bands = [
            RasterBand {
                y: 0,
                rows: 8,
                width: 8,
                stride: 1,
                data: &first,
            },
            RasterBand {
                y: 24,
                rows: 8,
                width: 8,
                stride: 1,
                data: &second,
            },
        ];
        let out = encode(&profile, &opts, 8, 32, &bands, 1);
        // 8 + 16 blank + 8 rows: three images of 8 rows each.
        assert_eq!(
            out.windows(4)
                .filter(|w| *w == [0x1D, 0x76, 0x30, 0])
                .count(),
            3,
            "{out:02X?}"
        );
    }

    #[test]
    fn overlapping_bands_and_width_changes_are_rejected() {
        let profile = profile_with(serde_json::json!({}));
        let opts = options(&profile, MediaTracking::Gap);
        let row = [0xFFu8; 2];
        let bands = [
            RasterBand {
                y: 0,
                rows: 1,
                width: 16,
                stride: 2,
                data: &row,
            },
            RasterBand {
                y: 0,
                rows: 1,
                width: 16,
                stride: 2,
                data: &row,
            },
        ];
        let setup = JobSetup {
            job: JobId::new(),
            options: opts.clone(),
            copies: 1,
            pages: Some(1),
            title: "t".into(),
        };
        let mut encoder = EscPosDriver.new_job(&profile, &setup).unwrap();
        let page = page(&opts, 16, 2);
        encoder.begin_page(&page, &mut Vec::new()).unwrap();
        encoder.band(&bands[0], &mut Vec::new()).unwrap();
        let error = encoder.band(&bands[1], &mut Vec::new()).unwrap_err();
        assert_eq!(error.code, ErrorCode::EInvalidDocument);

        let wide = RasterBand {
            y: 1,
            rows: 1,
            width: 24,
            stride: 3,
            data: &[0; 3],
        };
        let error = encoder.band(&wide, &mut Vec::new()).unwrap_err();
        assert_eq!(error.code, ErrorCode::EInvalidDocument);
    }

    #[test]
    fn copies_are_left_to_the_host() {
        // ESC/POS raster has no native copy command: the encoder emits one
        // page regardless of `copies` and the engine repeats the page.
        let profile = profile_with(serde_json::json!({}));
        let opts = options(&profile, MediaTracking::Gap);
        let raster = [0xA5u8; 4];
        let band = RasterBand {
            y: 0,
            rows: 4,
            width: 8,
            stride: 1,
            data: &raster,
        };
        let one = encode(&profile, &opts, 8, 4, &[band], 1);
        let three = encode(&profile, &opts, 8, 4, &[band], 3);
        assert_eq!(one, three);
    }

    #[test]
    fn zero_width_bands_are_ignored_and_bad_shapes_rejected() {
        let profile = profile_with(serde_json::json!({}));
        let opts = options(&profile, MediaTracking::Gap);
        let band = RasterBand {
            y: 0,
            rows: 1,
            width: 0,
            stride: 0,
            data: &[],
        };
        let setup = JobSetup {
            job: JobId::new(),
            options: opts.clone(),
            copies: 1,
            pages: None,
            title: "t".into(),
        };
        let mut encoder = EscPosDriver.new_job(&profile, &setup).unwrap();
        let mut out = Vec::new();
        encoder.band(&band, &mut out).unwrap();
        assert!(out.is_empty());
        let error = encoder
            .band(&RasterBand { rows: 0, ..band }, &mut Vec::new())
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::EInvalidDocument);
    }

    #[test]
    fn page_dimensions_are_limited() {
        let profile = profile_with(serde_json::json!({}));
        let opts = options(&profile, MediaTracking::Gap);
        let setup = JobSetup {
            job: JobId::new(),
            options: opts.clone(),
            copies: 1,
            pages: None,
            title: "t".into(),
        };
        let mut encoder = EscPosDriver.new_job(&profile, &setup).unwrap();
        let error = encoder
            .begin_page(&page(&opts, crate::MAX_DOTS + 1, 1), &mut Vec::new())
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::EInvalidDocument);
        encoder
            .begin_page(&page(&opts, crate::MAX_DOTS, 1), &mut Vec::new())
            .unwrap();
    }

    #[test]
    fn raw_passthrough_appends_checked_bytes_and_refuses_the_rest() {
        let profile = profile_with(serde_json::json!({}));
        let opts = options(&profile, MediaTracking::Gap);
        let setup = JobSetup {
            job: JobId::new(),
            options: opts.clone(),
            copies: 1,
            pages: None,
            title: "raw".into(),
        };
        let mut encoder = EscPosDriver.new_job(&profile, &setup).unwrap();
        let mut out = Vec::new();
        encoder.begin_job(&mut out).unwrap();
        let raw = [0x1B, 0x74, 0x00, 0x1D, 0x56, 0x00]; // code page + cut
        encoder.raw(&raw, &mut out).unwrap();
        assert!(out.ends_with(&raw));
        // A payload off the allow-list is refused whole and nothing is written (DRV-10).
        let before = out.clone();
        let error = encoder
            .raw(&[0x1B, 0x70, 0x00, 0x19, 0xFA], &mut out)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::EUnsupportedOption);
        assert_eq!(out, before);
    }
}
