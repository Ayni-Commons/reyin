//! The per-job CPCL encoder: label sessions (`! … PRINT`), `CG`/`EG` graphic
//! fields, copy counts via the session quantity, raw passthrough.

use reyin_model::driver::RawScope;
use reyin_model::options::{MediaTracking, ResolvedOptions};
use reyin_model::raster::{JobSetup, PageSetup, RasterBand};
use reyin_model::{Error, ErrorCode};

use crate::{
    DriverOptions, Graphics, MAX_COPIES, MAX_DOTS, contrast, speed_index, tone, um_to_dots,
};

/// Per-job encoder state (see `Driver::new_job`).
pub(crate) struct CpclJobEncoder {
    /// The raw allow-list for this printer's profile (`Driver::raw_filter(profile)`),
    /// the encoder's last line of defence; `None` refuses raw (fail closed).
    raw_filter: Option<reyin_model::driver::RawFilter>,
    options: DriverOptions,
    copies: u32,
    speed: reyin_model::capabilities::IntRange,
    /// Horizontal image offset in dots, applied to every graphic's x.
    left: u32,
    /// Page length in dots, for band bounds checks.
    page_length: u32,
    /// Page width in dots, for band bounds checks.
    page_width: u32,
    /// Tracking of the current page (`JOURNAL` omits `FORM`).
    journal: bool,
    /// True between `begin_page` and `end_page`: a raw payload is then a fragment.
    page_open: bool,
    /// Page and copies model behind `physical_labels` (DRV-9).
    labels: reyin_model::driver::LabelCounter,
}

impl CpclJobEncoder {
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
        setup: &JobSetup,
        speed: reyin_model::capabilities::IntRange,
    ) -> Self {
        Self {
            raw_filter: None,
            options,
            copies: setup.copies.max(1),
            speed,
            left: 0,
            page_length: 0,
            page_width: 0,
            labels: reyin_model::driver::LabelCounter::new(setup.copies),
            journal: false,
            page_open: false,
        }
    }

    /// The session header block through the tracking command.
    fn header(&self, opts: &ResolvedOptions, length: u32, out: &mut Vec<u8>) {
        out.extend_from_slice(
            format!(
                "! 0 {} {} {length} {}\r\nPAGE-WIDTH {}\r\n",
                opts.resolution.x, opts.resolution.y, self.copies, self.page_width,
            )
            .as_bytes(),
        );
        out.extend_from_slice(format!("CONTRAST {}\r\n", contrast(opts.darkness_pct)).as_bytes());
        out.extend_from_slice(
            format!("SPEED {}\r\n", speed_index(self.speed, opts.speed_ips_x10)).as_bytes(),
        );
        if self.options.tone {
            out.extend_from_slice(format!("TONE {}\r\n", tone(opts.darkness_pct)).as_bytes());
        }
        let tracking = match opts.media_tracking {
            MediaTracking::Gap => "GAP-SENSE",
            MediaTracking::Mark => "BAR-SENSE",
            MediaTracking::Continuous => "JOURNAL",
        };
        out.extend_from_slice(format!("{tracking}\r\n").as_bytes());
    }
}

impl reyin_model::driver::JobEncoder for CpclJobEncoder {
    fn physical_labels(&self) -> reyin_model::driver::PhysicalLabels {
        self.labels.total()
    }

    fn physical_labels_for(&self, pages: u32) -> reyin_model::driver::PhysicalLabels {
        self.labels.labels_for(pages)
    }

    fn begin_job(&mut self, _out: &mut Vec<u8>) -> Result<(), Error> {
        if self.copies > MAX_COPIES {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!(
                    "copy count {} exceeds CPCL quantity maximum {MAX_COPIES}",
                    self.copies
                ),
            ));
        }
        Ok(())
    }

    fn begin_page(&mut self, page: &PageSetup, out: &mut Vec<u8>) -> Result<(), Error> {
        self.labels.page();
        if page.width.0 == 0
            || page.length.0 == 0
            || page.width.0 > MAX_DOTS
            || page.length.0 > MAX_DOTS
        {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!(
                    "page dimensions {}x{} outside 1..={MAX_DOTS} dots",
                    page.width.0, page.length.0
                ),
            ));
        }
        self.page_width = page.width.0;
        self.page_length = page.length.0;
        self.journal = page.options.media_tracking == MediaTracking::Continuous;
        // A negative horizontal offset is not representable: `CG`/`EG` x is an
        // unsigned dot coordinate, so it clamps at the left edge.
        self.left = um_to_dots(page.options.media_left_offset, page.dpi.x)
            .clamp(0, i64::from(u32::MAX)) as u32;
        self.header(&page.options, page.length.0, out);
        self.page_open = true;
        Ok(())
    }

    fn band(&mut self, band: &RasterBand<'_>, out: &mut Vec<u8>) -> Result<(), Error> {
        band.validate()?;
        if band.width == 0 {
            return Ok(());
        }
        let stride = RasterBand::min_stride(band.width);
        if band.y + band.rows > self.page_length {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!(
                    "band rows {}..{} exceed page length {}",
                    band.y,
                    band.y + band.rows,
                    self.page_length
                ),
            ));
        }
        if self.left + band.width > self.page_width {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!(
                    "band width {} at x {} exceeds page width {}",
                    band.width, self.left, self.page_width
                ),
            ));
        }
        let last_mask = if band.width.is_multiple_of(8) {
            u8::MAX
        } else {
            u8::MAX << (8 - band.width % 8)
        };
        let mut packed = Vec::with_capacity(stride * band.rows as usize);
        for row in band.data.chunks_exact(band.stride) {
            let start = packed.len();
            packed.extend_from_slice(&row[..stride]);
            // Padding bits beyond `width` must be white (0), matching
            // `RasterBand`'s 1 = black convention and CPCL `CG`/`EG`.
            packed[start + stride - 1] &= last_mask;
        }
        let command = match self.options.graphics {
            Graphics::Compressed => "CG",
            Graphics::Expanded => "EG",
        };
        out.extend_from_slice(
            format!("{command} {stride} {} {} {} ", band.rows, self.left, band.y).as_bytes(),
        );
        match self.options.graphics {
            Graphics::Compressed => out.extend_from_slice(&packed),
            Graphics::Expanded => {
                const HEX: &[u8; 16] = b"0123456789ABCDEF";
                out.reserve(packed.len() * 2);
                for byte in &packed {
                    out.push(HEX[usize::from(byte >> 4)]);
                    out.push(HEX[usize::from(byte & 0x0F)]);
                }
            }
        }
        out.extend_from_slice(b"\r\n");
        Ok(())
    }

    fn end_page(&mut self, _page: &PageSetup, out: &mut Vec<u8>) -> Result<(), Error> {
        self.page_open = false;
        if !self.journal {
            // Feed to the top of the next form; meaningless on continuous stock.
            out.extend_from_slice(b"FORM\r\n");
        }
        out.extend_from_slice(b"PRINT\r\n");
        Ok(())
    }

    fn end_job(&mut self, _out: &mut Vec<u8>) -> Result<(), Error> {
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
    use reyin_model::options::MediaTracking;
    use reyin_model::testing::test_profile;
    use reyin_model::units::Um;

    use super::*;
    use crate::CpclDriver;
    use reyin_model::driver::Driver;

    #[allow(clippy::unwrap_used)]
    fn page(width: u32, length: u32, index: u32, tracking: MediaTracking) -> PageSetup {
        let mut profile = test_profile();
        profile.driver = "cpcl".into();
        profile
            .features
            .insert(reyin_model::capabilities::Features::CONTINUOUS);
        let options = reyin_model::options::PrintOptions {
            media_size: Some(reyin_model::media::MediaSize {
                width: Um::from_mm(48),
                length: Some(Um::from_mm(16)),
            }),
            media_tracking: Some(tracking),
            ..Default::default()
        }
        .resolve(&CpclDriver.capabilities(&profile))
        .unwrap();
        PageSetup {
            index,
            width: reyin_model::units::Dots(width),
            length: reyin_model::units::Dots(length),
            dpi: options.resolution,
            options,
            last: true,
        }
    }

    #[allow(clippy::unwrap_used)]
    fn encode(
        profile: &reyin_model::device::DeviceProfile,
        page: &PageSetup,
        bands: &[RasterBand<'_>],
        copies: u32,
    ) -> Vec<u8> {
        let setup = JobSetup {
            job: reyin_model::ids::JobId::new(),
            options: page.options.clone(),
            copies,
            pages: Some(1),
            title: "t".into(),
        };
        let mut encoder = CpclDriver.new_job(profile, &setup).unwrap();
        let mut out = Vec::new();
        encoder.begin_job(&mut out).unwrap();
        encoder.begin_page(page, &mut out).unwrap();
        for band in bands {
            encoder.band(band, &mut out).unwrap();
        }
        encoder.end_page(page, &mut out).unwrap();
        encoder.end_job(&mut out).unwrap();
        out
    }

    fn cpcl_profile(driver_options: serde_json::Value) -> reyin_model::device::DeviceProfile {
        let mut profile = test_profile();
        profile.driver = "cpcl".into();
        profile.driver_options = driver_options;
        profile
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn session_header_matches_the_spec() {
        let profile = cpcl_profile(serde_json::json!({}));
        let page = page(384, 128, 0, MediaTracking::Gap);
        let out = encode(&profile, &page, &[], 2);
        let text = String::from_utf8(out).unwrap();
        assert_eq!(
            text,
            "! 0 203 203 128 2\r\n\
             PAGE-WIDTH 384\r\n\
             CONTRAST 2\r\n\
             SPEED 3\r\n\
             GAP-SENSE\r\n\
             FORM\r\n\
             PRINT\r\n"
        );
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn tracking_modes_and_tone_option() {
        let profile = cpcl_profile(serde_json::json!({"tone": true}));
        let mark = page(384, 128, 0, MediaTracking::Mark);
        let out = encode(&profile, &mark, &[], 1);
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("TONE 51\r\n"), "{text}");
        assert!(text.contains("BAR-SENSE\r\n"), "{text}");
        assert!(text.ends_with("FORM\r\nPRINT\r\n"), "{text}");

        // JOURNAL omits FORM.
        let journal = page(384, 128, 0, MediaTracking::Continuous);
        let out = encode(&profile, &journal, &[], 1);
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("JOURNAL\r\n"), "{text}");
        assert!(text.ends_with("PRINT\r\n"), "{text}");
        assert!(!text.contains("FORM\r\n"), "{text}");
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn cg_binary_and_eg_hex_payloads() {
        // 9 dots wide: 1 1010 1000 -> A8 00 after padding mask (dot 8 white).
        let data = [0xA8u8, 0x7F];
        let band = RasterBand {
            y: 0,
            rows: 1,
            width: 9,
            stride: 2,
            data: &data,
        };
        let profile = cpcl_profile(serde_json::json!({"graphics": "cg"}));
        let page = page(16, 1, 0, MediaTracking::Gap);
        let out = encode(&profile, &page, &[band], 1);
        let at = out
            .windows(2)
            .position(|w| w == [0xA8, 0x00])
            .unwrap_or_else(|| panic!("CG payload not found in {out:02X?}"));
        assert_eq!(&out[at..at + 2], &[0xA8, 0x00]);

        let profile = cpcl_profile(serde_json::json!({"graphics": "eg"}));
        let out = encode(&profile, &page, &[band], 1);
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("EG 2 1 0 0 A800\r\n"), "{text}");
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn multi_band_pages_are_placed_at_their_y() {
        let rows = [0xFFu8; 8];
        let bands = [
            RasterBand {
                y: 0,
                rows: 4,
                width: 16,
                stride: 2,
                data: &rows,
            },
            RasterBand {
                y: 4,
                rows: 4,
                width: 16,
                stride: 2,
                data: &rows,
            },
        ];
        let profile = cpcl_profile(serde_json::json!({}));
        let page = page(16, 8, 0, MediaTracking::Gap);
        let out = encode(&profile, &page, &bands, 1);
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("CG 2 4 0 0 "), "{text}");
        assert!(text.contains("CG 2 4 0 4 "), "{text}");
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn left_offset_shifts_the_graphic_x() {
        let band = RasterBand {
            y: 0,
            rows: 1,
            width: 8,
            stride: 1,
            data: &[0xFF],
        };
        let profile = cpcl_profile(serde_json::json!({}));
        let mut page = page(64, 1, 0, MediaTracking::Gap);
        page.options.media_left_offset = Um::from_mm(5); // 40 dots at 203 dpi
        let out = encode(&profile, &page, &[band], 1);
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("CG 1 1 40 0 "), "{text}");
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn raw_passthrough_appends_checked_bytes_and_refuses_the_rest() {
        let profile = cpcl_profile(serde_json::json!({}));
        let page = page(8, 1, 0, MediaTracking::Gap);
        let setup = JobSetup {
            job: reyin_model::ids::JobId::new(),
            options: page.options.clone(),
            copies: 1,
            pages: None,
            title: "raw".into(),
        };
        let mut encoder = CpclDriver.new_job(&profile, &setup).unwrap();
        let mut out = Vec::new();
        encoder.begin_job(&mut out).unwrap();
        let raw = b"! 0 203 203 16 1\r\nPAGE-WIDTH 64\r\nPRINT\r\n";
        encoder.raw(raw, &mut out).unwrap();
        assert!(out.ends_with(raw));
        // A payload off the allow-list is refused whole and nothing is written (DRV-10).
        let before = out.clone();
        let error = encoder.raw(b"! UTILITIES\r\n", &mut out).unwrap_err();
        assert_eq!(error.code, ErrorCode::EUnsupportedOption);
        assert_eq!(out, before);
    }

    #[test]
    fn copy_counts_above_the_maximum_are_rejected() {
        let profile = cpcl_profile(serde_json::json!({}));
        let page = page(8, 1, 0, MediaTracking::Gap);
        let setup = JobSetup {
            job: reyin_model::ids::JobId::new(),
            options: page.options.clone(),
            copies: MAX_COPIES + 1,
            pages: None,
            title: "t".into(),
        };
        let mut encoder = CpclDriver.new_job(&profile, &setup).unwrap();
        let error = encoder.begin_job(&mut Vec::new()).unwrap_err();
        assert_eq!(error.code, ErrorCode::EInvalidDocument);
    }

    #[test]
    fn page_dimensions_are_limited() {
        let profile = cpcl_profile(serde_json::json!({}));
        let good = page(8, 1, 0, MediaTracking::Gap);
        let setup = JobSetup {
            job: reyin_model::ids::JobId::new(),
            options: good.options.clone(),
            copies: 1,
            pages: None,
            title: "t".into(),
        };
        let mut encoder = CpclDriver.new_job(&profile, &setup).unwrap();
        let too_wide = page(MAX_DOTS + 1, 1, 0, MediaTracking::Gap);
        let error = encoder.begin_page(&too_wide, &mut Vec::new()).unwrap_err();
        assert_eq!(error.code, ErrorCode::EInvalidDocument);
        let zero = page(0, 1, 0, MediaTracking::Gap);
        let error = encoder.begin_page(&zero, &mut Vec::new()).unwrap_err();
        assert_eq!(error.code, ErrorCode::EInvalidDocument);
        encoder.begin_page(&good, &mut Vec::new()).unwrap();
    }

    #[test]
    fn bands_outside_the_page_are_rejected() {
        let profile = cpcl_profile(serde_json::json!({}));
        let page = page(16, 4, 0, MediaTracking::Gap);
        let setup = JobSetup {
            job: reyin_model::ids::JobId::new(),
            options: page.options.clone(),
            copies: 1,
            pages: None,
            title: "t".into(),
        };
        let mut encoder = CpclDriver.new_job(&profile, &setup).unwrap();
        encoder.begin_page(&page, &mut Vec::new()).unwrap();
        let band = RasterBand {
            y: 2,
            rows: 4,
            width: 8,
            stride: 1,
            data: &[0; 4],
        };
        let error = encoder.band(&band, &mut Vec::new()).unwrap_err();
        assert_eq!(error.code, ErrorCode::EInvalidDocument);
        let band = RasterBand {
            y: 0,
            rows: 2,
            width: 17,
            stride: 3,
            data: &[0; 6],
        };
        let error = encoder.band(&band, &mut Vec::new()).unwrap_err();
        assert_eq!(error.code, ErrorCode::EInvalidDocument);
    }

    #[test]
    fn zero_width_bands_are_ignored_and_bad_shapes_rejected() {
        let profile = cpcl_profile(serde_json::json!({}));
        let page = page(8, 1, 0, MediaTracking::Gap);
        let setup = JobSetup {
            job: reyin_model::ids::JobId::new(),
            options: page.options.clone(),
            copies: 1,
            pages: None,
            title: "t".into(),
        };
        let mut encoder = CpclDriver.new_job(&profile, &setup).unwrap();
        encoder.begin_page(&page, &mut Vec::new()).unwrap();
        let band = RasterBand {
            y: 0,
            rows: 1,
            width: 0,
            stride: 0,
            data: &[],
        };
        let mut out = Vec::new();
        encoder.band(&band, &mut out).unwrap();
        assert!(out.is_empty());
        let error = encoder
            .band(&RasterBand { rows: 0, ..band }, &mut Vec::new())
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::EInvalidDocument);
    }
}
