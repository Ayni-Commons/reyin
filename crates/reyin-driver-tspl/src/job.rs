//! The per-job TSPL encoder: page headers, `BITMAP` bands, copies, raw passthrough.

use reyin_model::device::DarknessRange;
use reyin_model::driver::{RawRefusal, RawRefusalKind, RawScope};
use reyin_model::options::ResolvedOptions;
use reyin_model::raster::{JobSetup, PageSetup, RasterBand};
use reyin_model::units::Dpi;
use reyin_model::{Error, ErrorCode};

use crate::DriverOptions;

/// Bitmap polarity of the printer's `BITMAP` command: whether 0 bits or 1 bits
/// burn a dot. Most TSPL firmware prints 0 bits (zero-is-black); some
/// compatibles invert this (one-is-black).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Polarity {
    /// A 0 bit prints a dot; the driver inverts each raster byte.
    #[default]
    ZeroIsBlack,
    /// A 1 bit prints a dot; raster bytes are sent unchanged.
    OneIsBlack,
}

impl Polarity {
    /// Parse a `bitmap_polarity` driver option value.
    pub(crate) fn from_option(value: &str) -> Option<Self> {
        match value {
            "zero-is-black" => Some(Self::ZeroIsBlack),
            "one-is-black" => Some(Self::OneIsBlack),
            _ => None,
        }
    }
}

/// Per-job encoder state (see `Driver::new_job`).
pub(crate) struct TsplJobEncoder {
    /// The raw allow-list for this printer's profile (`Driver::raw_filter(profile)`),
    /// the encoder's last line of defence; `None` refuses raw (fail closed).
    raw_filter: Option<reyin_model::driver::RawFilter>,
    options: DriverOptions,
    copies: u32,
    darkness: DarknessRange,
    speed_min_x10: i32,
    speed_max_x10: i32,
    /// Horizontal image offset in dots, applied to every band's `BITMAP` x.
    left: u32,
    /// The widest image the printer can print, in dots (profile `max_width_dots`).
    max_width_dots: u32,
    /// True between `begin_page` and `end_page`.
    in_page: bool,
    /// Raw element bytes of the current page. They are written after the
    /// raster bands: a full-page `BITMAP` in mode 0 overwrites everything drawn
    /// before it, so a raw `TEXT` or `BARCODE` sent first would vanish.
    pending_raw: Vec<u8>,
    /// Whether a whole raw job already got its `CODEPAGE` line.
    raw_job_codepage_sent: bool,
    /// Page and copies model behind `physical_labels` (DRV-9).
    labels: reyin_model::driver::LabelCounter,
}

impl TsplJobEncoder {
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
        darkness: DarknessRange,
        speed_min_x10: i32,
        speed_max_x10: i32,
        max_width_dots: u32,
    ) -> Self {
        let per_page = if options.use_native_copies {
            setup.copies
        } else {
            1
        };
        Self {
            raw_filter: None,
            options,
            copies: setup.copies.max(1),
            darkness,
            speed_min_x10,
            speed_max_x10,
            left: 0,
            max_width_dots,
            in_page: false,
            pending_raw: Vec::new(),
            labels: reyin_model::driver::LabelCounter::new(per_page),
            raw_job_codepage_sent: false,
        }
    }

    /// The per-page header block, also used (without `CLS`) by
    /// `settings_commands`. `size` is `(width, length)` in dots.
    fn header(
        &self,
        size: (u32, u32),
        dpi: Dpi,
        opts: &ResolvedOptions,
        cls: bool,
        out: &mut Vec<u8>,
    ) {
        out.extend_from_slice(
            format!(
                "SIZE {} mm,{} mm\r\n",
                crate::mm(crate::dots_to_tenths_mm(size.0, dpi.x)),
                crate::mm(crate::dots_to_tenths_mm(size.1, dpi.y))
            )
            .as_bytes(),
        );
        crate::tracking_line(&self.options, opts.media_tracking, out);
        out.extend_from_slice(
            format!(
                "DIRECTION {},{}\r\nREFERENCE 0,0\r\n",
                self.options.direction, self.options.mirror
            )
            .as_bytes(),
        );
        crate::write_adjustments(opts, out);
        out.extend_from_slice(
            format!(
                "SPEED {}\r\nDENSITY {}\r\n",
                crate::speed_ips(self.speed_min_x10, self.speed_max_x10, opts.speed_ips_x10),
                self.darkness.to_native(opts.darkness_pct).clamp(0, 15)
            )
            .as_bytes(),
        );
        crate::set_line(opts.label_mode, opts.cut_every, out);
        if cls {
            out.extend_from_slice(b"CLS\r\n");
        }
    }
}

impl reyin_model::driver::JobEncoder for TsplJobEncoder {
    fn physical_labels(&self) -> reyin_model::driver::PhysicalLabels {
        self.labels.total()
    }

    fn physical_labels_for(&self, pages: u32) -> reyin_model::driver::PhysicalLabels {
        self.labels.labels_for(pages)
    }

    fn begin_job(&mut self, _out: &mut Vec<u8>) -> Result<(), Error> {
        if self.options.use_native_copies && self.copies > crate::MAX_NATIVE_COPIES {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!(
                    "native copy count {} exceeds {}",
                    self.copies,
                    crate::MAX_NATIVE_COPIES
                ),
            ));
        }
        // `CODEPAGE` is written with the first raw element of a page, not here:
        // a raster job has no text and some TSPL firmware rejects the command.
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
        // A negative horizontal offset is not representable: `BITMAP` x is an
        // unsigned dot coordinate, so it clamps at the left edge (only a shift to
        // the right works). A shift that would push the image past the printable
        // width is limited so the right edge is not cut off.
        let shift = crate::um_to_dots(page.options.media_left_offset, page.dpi.x)
            .clamp(0, i64::from(u32::MAX)) as u32;
        let room = self.max_width_dots.saturating_sub(page.width.0);
        self.left = shift.min(room);
        self.in_page = true;
        self.pending_raw.clear();
        let cls = self.options.cls_per_page || page.index == 0;
        self.header(
            (page.width.0, page.length.0),
            page.dpi,
            &page.options,
            cls,
            out,
        );
        Ok(())
    }

    fn band(&mut self, band: &RasterBand<'_>, out: &mut Vec<u8>) -> Result<(), Error> {
        band.validate()?;
        if band.width == 0 {
            return Ok(());
        }
        let stride = RasterBand::min_stride(band.width);
        let last_mask = if band.width.is_multiple_of(8) {
            u8::MAX
        } else {
            u8::MAX << (8 - band.width % 8)
        };
        let mut packed = Vec::with_capacity(stride * band.rows as usize);
        for row in band.data.chunks_exact(band.stride) {
            let start = packed.len();
            packed.extend_from_slice(&row[..stride]);
            // Padding bits must be white (0); with zero-is-black polarity the
            // inversion below turns them into white (1) on the wire.
            packed[start + stride - 1] &= last_mask;
        }
        if self.options.polarity == Polarity::ZeroIsBlack {
            for byte in &mut packed {
                *byte = !*byte;
            }
        }
        out.extend_from_slice(
            format!("BITMAP {},{},{stride},{},0,", self.left, band.y, band.rows).as_bytes(),
        );
        out.extend_from_slice(&packed);
        out.extend_from_slice(b"\r\n");
        Ok(())
    }

    fn end_page(&mut self, _page: &PageSetup, out: &mut Vec<u8>) -> Result<(), Error> {
        self.in_page = false;
        if !self.pending_raw.is_empty() {
            if !self.options.codepage.is_empty() {
                out.extend_from_slice(format!("CODEPAGE {}\r\n", self.options.codepage).as_bytes());
            }
            out.append(&mut self.pending_raw);
        }
        let copies = if self.options.use_native_copies {
            self.copies
        } else {
            1
        };
        out.extend_from_slice(format!("PRINT 1,{copies}\r\n").as_bytes());
        Ok(())
    }

    fn end_job(&mut self, _out: &mut Vec<u8>) -> Result<(), Error> {
        Ok(())
    }

    fn raw(&mut self, data: &[u8], out: &mut Vec<u8>) -> Result<(), Error> {
        self.labels.raw();
        // The allow-list runs first and whatever the page state: an element inside a
        // page is a fragment, anything else is a whole raw job. Nothing is buffered or
        // written on refusal, and only checked bytes ever reach `pending_raw` or `out`.
        // A whole raw job goes straight out; a raw element inside a page waits for the
        // bands (see `pending_raw`) and is written just before `PRINT`.
        if self.in_page {
            self.check_raw(RawScope::Element, data)?;
            if self.pending_raw.len() + data.len() > crate::raw::MAX_JOB_BYTES {
                return Err(
                    RawRefusal::new(RawRefusalKind::TooLarge, crate::raw::MAX_JOB_BYTES).into(),
                );
            }
            self.pending_raw.extend_from_slice(data);
        } else {
            self.check_raw(RawScope::Job, data)?;
            // A hand-written job keeps the codepage line it always had.
            if !self.raw_job_codepage_sent && !self.options.codepage.is_empty() {
                out.extend_from_slice(format!("CODEPAGE {}\r\n", self.options.codepage).as_bytes());
            }
            self.raw_job_codepage_sent = true;
            out.extend_from_slice(data);
        }
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use reyin_model::options::{LabelMode, MediaTracking};
    use reyin_model::testing::test_profile;

    use super::*;
    use crate::TsplDriver;
    use reyin_model::driver::Driver;

    #[allow(clippy::unwrap_used)]
    fn page(width: u32, length: u32, index: u32) -> PageSetup {
        let mut profile = test_profile();
        profile.driver = "tspl".into();
        let options = reyin_model::options::PrintOptions {
            media_size: Some(reyin_model::media::MediaSize {
                width: reyin_model::units::Um::from_mm(100),
                length: Some(reyin_model::units::Um::from_mm(150)),
            }),
            ..Default::default()
        }
        .resolve(&TsplDriver.capabilities(&profile))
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
        let mut encoder = TsplDriver.new_job(profile, &setup).unwrap();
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

    #[allow(clippy::unwrap_used)]
    fn tspl_profile(driver_options: serde_json::Value) -> reyin_model::device::DeviceProfile {
        let mut profile = test_profile();
        profile.driver = "tspl".into();
        profile.ranges.darkness = DarknessRange {
            min: 0,
            max: 100,
            default: 50,
            native_min: 0,
            native_max: 15,
        };
        profile.driver_options = driver_options;
        profile
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn page_header_matches_the_spec() {
        let profile = tspl_profile(serde_json::json!({}));
        let page = page(384, 128, 0);
        let out = encode(&profile, &page, &[], 1);
        let text = String::from_utf8(out).unwrap();
        assert_eq!(
            text,
            "SIZE 48.0 mm,16.0 mm\r\n\
             GAP 2.0 mm,0 mm\r\n\
             DIRECTION 0,0\r\n\
             REFERENCE 0,0\r\n\
             OFFSET 0.0 mm\r\n\
             SHIFT 0\r\n\
             SPEED 4\r\n\
             DENSITY 8\r\n\
             SET TEAR ON\r\n\
             CLS\r\n\
             PRINT 1,1\r\n"
        );
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn direction_and_mirror_options_reach_the_header() {
        let page = page(384, 128, 0);
        let profile = tspl_profile(serde_json::json!({"direction": 1}));
        let text = String::from_utf8(encode(&profile, &page, &[], 1)).unwrap();
        assert!(
            text.contains("DIRECTION 1,0\r\nREFERENCE 0,0\r\n"),
            "{text}"
        );
        let profile = tspl_profile(serde_json::json!({"mirror": 1}));
        let text = String::from_utf8(encode(&profile, &page, &[], 1)).unwrap();
        assert!(text.contains("DIRECTION 0,1\r\n"), "{text}");
        let profile = tspl_profile(serde_json::json!({"direction": 1, "mirror": 1}));
        let text = String::from_utf8(encode(&profile, &page, &[], 1)).unwrap();
        assert!(text.contains("DIRECTION 1,1\r\n"), "{text}");
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn bad_direction_values_are_rejected() {
        for bad in [
            serde_json::json!({"direction": 2}),
            serde_json::json!({"mirror": "yes"}),
            serde_json::json!({"direction": -1}),
        ] {
            let profile = tspl_profile(bad.clone());
            let page = page(8, 1, 0);
            let setup = JobSetup {
                job: reyin_model::ids::JobId::new(),
                options: page.options.clone(),
                copies: 1,
                pages: None,
                title: "t".into(),
            };
            assert!(TsplDriver.new_job(&profile, &setup).is_err(), "{bad}");
            assert!(!TsplDriver.validate_options(&bad).is_empty(), "{bad}");
        }
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn continuous_mark_and_cutter_modes() {
        let profile = tspl_profile(serde_json::json!({}));
        let mut continuous = page(8, 1, 0);
        continuous.options.media_tracking = MediaTracking::Continuous;
        continuous.options.label_mode = LabelMode::CutterDelayed;
        let out = encode(&profile, &continuous, &[], 1);
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("GAP 0 mm,0 mm\r\n"), "{text}");
        assert!(text.contains("SET CUTTER BATCH\r\n"), "{text}");

        let mut mark = page(8, 1, 0);
        mark.options.media_tracking = MediaTracking::Mark;
        mark.options.label_mode = LabelMode::Cutter;
        mark.options.cut_every = Some(2);
        let out = encode(&profile, &mark, &[], 1);
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("BLINE 3.0 mm,0 mm\r\n"), "{text}");
        assert!(text.contains("SET CUTTER 2\r\n"), "{text}");
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn zero_is_black_inverts_and_one_is_black_passes_through() {
        // 9 dots wide: 1 1010 1000 -> A8 00 after packing (dot 8 is padding).
        let data = [0xA8, 0x7F];
        let band = RasterBand {
            y: 0,
            rows: 1,
            width: 9,
            stride: 2,
            data: &data,
        };
        let profile = tspl_profile(serde_json::json!({"bitmap_polarity": "zero-is-black"}));
        let page = page(16, 1, 0);
        let out = encode(&profile, &page, &[band], 1);
        let at = out.windows(2).position(|w| w == [0x57, 0xFF]).unwrap();
        assert_eq!(&out[at..at + 2], &[0x57, 0xFF]);

        let profile = tspl_profile(serde_json::json!({"bitmap_polarity": "one-is-black"}));
        let out = encode(&profile, &page, &[band], 1);
        let at = out.windows(2).position(|w| w == [0xA8, 0x00]).unwrap();
        assert_eq!(&out[at..at + 2], &[0xA8, 0x00]);
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn padding_bits_are_white_in_the_target_polarity() {
        // One black dot at x=0 of a 9-dot row: byte 1 holds only padding bits.
        let band = RasterBand {
            y: 0,
            rows: 1,
            width: 9,
            stride: 2,
            data: &[0x80, 0x7F],
        };
        for (option, want) in [
            ("zero-is-black", [0x7F, 0xFF]), // inverted: dots 0, padding 1 (white)
            ("one-is-black", [0x80, 0x00]),  // padding stays 0 (white)
        ] {
            let profile = tspl_profile(serde_json::json!({"bitmap_polarity": option}));
            let page = page(16, 1, 0);
            let out = encode(&profile, &page, &[band], 1);
            let at = out
                .windows(2)
                .position(|w| w == want)
                .unwrap_or_else(|| panic!("{want:02X?} not found in {out:02X?}"));
            assert_eq!(&out[at..at + 2], &want);
        }
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn native_copies_and_cls_per_page() {
        let raster = [0u8; 1];
        let band = RasterBand {
            y: 0,
            rows: 1,
            width: 8,
            stride: 1,
            data: &raster,
        };
        let profile = tspl_profile(serde_json::json!({"use_native_copies": true}));
        let first_page = page(8, 1, 0);
        let out = encode(&profile, &first_page, &[band], 5);
        assert!(
            out.ends_with(b"PRINT 1,5\r\n"),
            "{}",
            String::from_utf8_lossy(&out)
        );

        let profile = tspl_profile(serde_json::json!({"cls_per_page": false}));
        let mut first = page(8, 1, 0);
        let out = encode(&profile, &first, &[band], 1);
        assert_eq!(out.windows(5).filter(|w| *w == b"CLS\r\n").count(), 1);
        first.index = 1;
        let out = encode(&profile, &first, &[band], 1);
        assert!(
            !out.windows(5).any(|w| w == b"CLS\r\n"),
            "{}",
            String::from_utf8_lossy(&out)
        );
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_right_shift_never_pushes_the_image_past_the_printable_width() {
        // max_width_dots is 832 in the test profile; a 800-dot image has 32 dots of room.
        let mut profile = tspl_profile(serde_json::json!({}));
        profile.media.max_width_dots = 832;
        let mut p = page(800, 8, 0);
        p.options.media_left_offset = reyin_model::units::Um::from_mm(10); // 80 dots
        let data = vec![0u8; 100];
        let out = encode(
            &profile,
            &p,
            &[RasterBand {
                y: 0,
                rows: 1,
                width: 800,
                stride: 100,
                data: &data,
            }],
            1,
        );
        let text = String::from_utf8_lossy(&out);
        assert!(
            text.contains("BITMAP 32,0,"),
            "limited to the 32 dots of room: {text}"
        );
        // A negative shift cannot be drawn (BITMAP x is unsigned): it stays at 0.
        p.options.media_left_offset = reyin_model::units::Um::from_mm(-3);
        let out = encode(
            &profile,
            &p,
            &[RasterBand {
                y: 0,
                rows: 1,
                width: 800,
                stride: 100,
                data: &data,
            }],
            1,
        );
        assert!(String::from_utf8_lossy(&out).contains("BITMAP 0,0,"));
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn offsets_and_left_shift() {
        let profile = tspl_profile(serde_json::json!({}));
        let mut p = page(203, 37, 0);
        p.options.tear_offset = reyin_model::units::Um::from_mm(-1);
        p.options.media_top_offset = reyin_model::units::Um::from_mm(1);
        p.options.media_left_offset = reyin_model::units::Um::from_mm(5);
        let out = encode(
            &profile,
            &p,
            &[RasterBand {
                y: 0,
                rows: 1,
                width: 8,
                stride: 1,
                data: &[0],
            }],
            1,
        );
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("OFFSET -1.0 mm\r\n"), "{text}");
        assert!(text.contains("SHIFT 8\r\n"), "{text}");
        assert!(text.contains("BITMAP 40,0,"), "{text}"); // 5 mm = 40 dots at 203 dpi
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn raw_passthrough_appends_checked_bytes_and_refuses_the_rest() {
        let profile = tspl_profile(serde_json::json!({}));
        let p = page(8, 1, 0);
        let setup = JobSetup {
            job: reyin_model::ids::JobId::new(),
            options: p.options.clone(),
            copies: 1,
            pages: None,
            title: "raw".into(),
        };
        let mut encoder = TsplDriver.new_job(&profile, &setup).unwrap();
        let mut out = Vec::new();
        encoder.begin_job(&mut out).unwrap();
        // A full raw job (no page) passes bytes through unchanged.
        let raw = b"SIZE 4,2\r\nCLS\r\nPRINT 1\r\n";
        encoder.raw(raw, &mut out).unwrap();
        assert!(out.ends_with(raw));
        // Inside a page, raw bytes wait for the bands and land just before PRINT,
        // so a full-page BITMAP cannot overwrite them.
        out.clear();
        encoder.begin_page(&p, &mut out).unwrap();
        let after_header = out.len();
        encoder
            .raw(b"BARCODE 0,0,\"128\",40,40\r\n", &mut out)
            .unwrap();
        assert_eq!(out.len(), after_header, "nothing is written yet");
        encoder.end_page(&p, &mut out).unwrap();
        let text = String::from_utf8_lossy(&out).to_string();
        let barcode = text.find("BARCODE 0,0").expect("raw barcode written");
        let print = text.find("PRINT 1").expect("PRINT written");
        assert!(barcode < print, "{text}");
        assert!(text.contains("CODEPAGE UTF-8"), "{text}");
        // A payload off the allow-list is refused whole and nothing is written (DRV-10).
        let before = out.clone();
        let error = encoder.raw(b"KILL \"A.BAS\"\r\n", &mut out).unwrap_err();
        assert_eq!(error.code, ErrorCode::EUnsupportedOption);
        assert_eq!(out, before);
    }

    #[test]
    fn native_copies_reject_100000() {
        let profile = tspl_profile(serde_json::json!({"use_native_copies": true}));
        let p = page(8, 1, 0);
        let setup = JobSetup {
            job: reyin_model::ids::JobId::new(),
            options: p.options.clone(),
            copies: 100_000,
            pages: None,
            title: "t".into(),
        };
        let mut encoder = TsplDriver.new_job(&profile, &setup).unwrap();
        let error = encoder.begin_job(&mut Vec::new()).unwrap_err();
        assert_eq!(error.code, ErrorCode::EInvalidDocument);
    }

    #[test]
    fn page_dimensions_are_limited() {
        let profile = tspl_profile(serde_json::json!({}));
        let mut encoder = {
            let p = page(8, 1, 0);
            let setup = JobSetup {
                job: reyin_model::ids::JobId::new(),
                options: p.options.clone(),
                copies: 1,
                pages: None,
                title: "t".into(),
            };
            TsplDriver.new_job(&profile, &setup).unwrap()
        };
        let p = page(crate::MAX_DOTS + 1, 1, 0);
        let error = encoder.begin_page(&p, &mut Vec::new()).unwrap_err();
        assert_eq!(error.code, ErrorCode::EInvalidDocument);
        let ok = page(crate::MAX_DOTS, 1, 0);
        encoder.begin_page(&ok, &mut Vec::new()).unwrap();
    }

    #[test]
    fn zero_width_bands_are_ignored_and_bad_shapes_rejected() {
        let profile = tspl_profile(serde_json::json!({}));
        let p = page(8, 1, 0);
        let setup = JobSetup {
            job: reyin_model::ids::JobId::new(),
            options: p.options.clone(),
            copies: 1,
            pages: None,
            title: "t".into(),
        };
        let mut encoder = TsplDriver.new_job(&profile, &setup).unwrap();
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
