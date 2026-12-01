//! The per-job EPL2 encoder: `N … P` page programs, `GW` direct graphic
//! writes, polarity, copies, raw passthrough.

use reyin_model::device::DarknessRange;
use reyin_model::driver::RawScope;
use reyin_model::options::{MediaTracking, ResolvedOptions};
use reyin_model::raster::{JobSetup, PageSetup, RasterBand};
use reyin_model::units::Um;
use reyin_model::{Error, ErrorCode};

use crate::{DriverOptions, LEFT_LIMIT_DOTS, MAX_DOTS, OFFSET_LIMIT_DOTS, Tracking};

/// Largest label-set count one `P` command accepts (1–65535). Larger job copy
/// counts are emitted as repeated `P` commands: `P` does not clear the image
/// buffer, so each one reprints the current page.
const MAX_P_SETS: u32 = 65_535;

/// Bitmap polarity of the printer's `GW` command: whether 0 bits or 1 bits
/// burn a dot. EPL2 `GW` data prints 0 bits on this printer family
/// (zero-is-black), so the driver inverts each raster byte by default.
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
pub(crate) struct EplJobEncoder {
    /// The raw allow-list for this printer's profile (`Driver::raw_filter(profile)`),
    /// the encoder's last line of defence; `None` refuses raw (fail closed).
    raw_filter: Option<reyin_model::driver::RawFilter>,
    options: DriverOptions,
    copies: u32,
    darkness: DarknessRange,
    speed_min_x10: i32,
    speed_max_x10: i32,
    /// Horizontal image offset in dots, added to every band's `GW` x.
    left: u32,
    /// Vertical image offset in dots, added to every band's `GW` y.
    top: u32,
    dpi_x: u16,
    dpi_y: u16,
    /// Width of the open page in dots (`None` between pages), so `band` can
    /// reject graphics that would land outside the page.
    page_width_dots: Option<u32>,
    /// Length of the open page in dots (`None` between pages).
    page_length_dots: Option<u32>,
    /// Page and copies model behind `physical_labels` (DRV-9).
    labels: reyin_model::driver::LabelCounter,
}

impl EplJobEncoder {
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
    ) -> Self {
        Self {
            raw_filter: None,
            options,
            copies: setup.copies.max(1),
            darkness,
            speed_min_x10,
            speed_max_x10,
            left: 0,
            top: 0,
            dpi_x: 203,
            dpi_y: 203,
            labels: reyin_model::driver::LabelCounter::new(setup.copies),
            page_width_dots: None,
            page_length_dots: None,
        }
    }
}

/// Micrometres to dots at `dpi`, rounded half away from zero.
fn um_to_dots(um: Um, dpi: u16) -> i64 {
    let n = i64::from(um.0) * i64::from(dpi);
    if n >= 0 {
        (n + 12_700) / 25_400
    } else {
        -((-n + 12_700) / 25_400)
    }
}

/// The `Q` form-length line for a tracking mode: `Q{len},{gap}`,
/// `Q{len},B{mark}+{offset}` or `Q{len},0` (continuous). The black-line offset
/// p3 is required by the guide, so it is emitted even when zero; the gap and
/// continuous offset is appended only when non-zero.
pub(crate) fn form_length_line(
    length: u32,
    tracking: MediaTracking,
    options: &DriverOptions,
    dpi_y: u16,
    tear_offset: Um,
) -> String {
    let offset = um_to_dots(tear_offset, dpi_y).clamp(0, OFFSET_LIMIT_DOTS) as u32;
    match tracking {
        MediaTracking::Gap => {
            let gap = Tracking::from_tenths_mm(options.gap_tenths_mm, dpi_y);
            if offset > 0 {
                format!("Q{length},{}+{offset}\n", gap.dots)
            } else {
                format!("Q{length},{}\n", gap.dots)
            }
        }
        MediaTracking::Mark => {
            let mark = Tracking::from_tenths_mm(options.mark_tenths_mm, dpi_y);
            format!("Q{length},B{}+{offset}\n", mark.dots)
        }
        MediaTracking::Continuous => {
            if offset > 0 {
                format!("Q{length},0+{offset}\n")
            } else {
                format!("Q{length},0\n")
            }
        }
    }
}

/// The `O` hardware-options line. Each `O` command replaces the full option set, so the
/// line always carries every selected option, and it is always written: a bare `O`
/// clears what an earlier raw job left set. It is `None` never, kept as an
/// `Option` for the callers. `C[p1]` accepts 1–255 labels per cut, so a `cut_every`
/// outside that range is a typed reject rather than a line the printer drops.
pub(crate) fn options_line(opts: &ResolvedOptions) -> Result<Option<String>, Error> {
    use reyin_model::options::{LabelMode, PrintMethod};

    let mut line = String::from("O");
    if opts.print_method == PrintMethod::DirectThermal {
        line.push('D');
    }
    match opts.label_mode {
        LabelMode::Cutter => {
            let every = opts.cut_every.unwrap_or(1);
            if !(1..=255).contains(&every) {
                return Err(Error::new(
                    ErrorCode::EInvalidDocument,
                    format!("cut_every {every} is outside the 1–255 labels-per-cut range"),
                ));
            }
            line.push_str(&format!("C{every}"));
        }
        LabelMode::CutterDelayed => line.push_str("Cb"),
        LabelMode::PeelOff | LabelMode::Applicator => line.push('P'),
        LabelMode::TearOff | LabelMode::Rewind | LabelMode::Kiosk => {}
    }
    Ok(Some(format!("{line}\n")))
}

impl reyin_model::driver::JobEncoder for EplJobEncoder {
    fn physical_labels(&self) -> reyin_model::driver::PhysicalLabels {
        self.labels.total()
    }

    fn physical_labels_for(&self, pages: u32) -> reyin_model::driver::PhysicalLabels {
        self.labels.labels_for(pages)
    }

    fn begin_job(&mut self, out: &mut Vec<u8>) -> Result<(), Error> {
        self.page_width_dots = None;
        self.page_length_dots = None;
        if self.options.line_mode {
            // Return a printer left in EPL1 line mode to page mode.
            out.extend_from_slice(b"\x1bEPL2\n");
        }
        Ok(())
    }

    fn begin_page(&mut self, page: &PageSetup, out: &mut Vec<u8>) -> Result<(), Error> {
        self.labels.page();
        if page.width.0 > MAX_DOTS || page.length.0 > MAX_DOTS {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!(
                    "page dimensions {}x{} exceed {} dots",
                    page.width.0, page.length.0, MAX_DOTS
                ),
            ));
        }
        self.dpi_x = page.dpi.x;
        self.dpi_y = page.dpi.y;
        // `GW` x and y are unsigned dot coordinates; negative offsets clamp at
        // the page origin.
        self.left =
            um_to_dots(page.options.media_left_offset, page.dpi.x).clamp(0, LEFT_LIMIT_DOTS) as u32;
        self.top = um_to_dots(page.options.media_top_offset, page.dpi.y).clamp(0, OFFSET_LIMIT_DOTS)
            as u32;

        let opts = &page.options;
        out.extend_from_slice(b"N\n");
        out.extend_from_slice(format!("q{}\n", page.width.0).as_bytes());
        out.extend_from_slice(
            form_length_line(
                page.length.0,
                opts.media_tracking,
                &self.options,
                page.dpi.y,
                opts.tear_offset,
            )
            .as_bytes(),
        );
        out.extend_from_slice(
            format!(
                "S{}\nD{}\nZT\n",
                crate::speed_code(self.speed_min_x10, self.speed_max_x10, opts.speed_ips_x10),
                self.darkness.to_native(opts.darkness_pct).clamp(0, 15)
            )
            .as_bytes(),
        );
        // The reference point is allowed in a raw job and the printer may keep it, so the
        // driver resets it on every page (the default, so harmless when it was never
        // set). Not confirmed from the EPL2 reference whether it persists.
        out.extend_from_slice(b"R0,0\n");
        if let Some(line) = options_line(opts)? {
            out.extend_from_slice(line.as_bytes());
        }
        self.page_width_dots = Some(page.width.0);
        self.page_length_dots = Some(page.length.0);
        Ok(())
    }

    fn band(&mut self, band: &RasterBand<'_>, out: &mut Vec<u8>) -> Result<(), Error> {
        band.validate()?;
        if band.width == 0 {
            return Ok(());
        }
        // `GW` x and y are absolute dot coordinates on the open page, so a
        // band that does not fit the page would draw clipped (or nowhere)
        // instead of failing the job.
        let (page_width, page_length) = match (self.page_width_dots, self.page_length_dots) {
            (Some(width), Some(length)) => (u64::from(width), u64::from(length)),
            _ => {
                return Err(Error::new(
                    ErrorCode::EInvalidDocument,
                    "raster band outside an open page",
                ));
            }
        };
        if u64::from(self.left) + u64::from(band.width) > page_width {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!(
                    "band spans dots {}..{} but the page is only {} dots wide",
                    self.left,
                    u64::from(self.left) + u64::from(band.width),
                    page_width
                ),
            ));
        }
        let band_bottom = u64::from(self.top) + u64::from(band.y) + u64::from(band.rows);
        if band_bottom > page_length {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!(
                    "band ends at dot {band_bottom} but the page is only {} dots long",
                    page_length
                ),
            ));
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
        let x = self.left;
        let y = band.y.saturating_add(self.top);
        out.extend_from_slice(format!("GW{x},{y},{stride},{},", band.rows).as_bytes());
        out.extend_from_slice(&packed);
        out.extend_from_slice(b"\n");
        Ok(())
    }

    fn end_page(&mut self, _page: &PageSetup, out: &mut Vec<u8>) -> Result<(), Error> {
        self.page_width_dots = None;
        self.page_length_dots = None;
        // `P` does not clear the image buffer (only `N` does), so copy counts
        // above the 65535 one `P` accepts are emitted as repeated `P` commands.
        let mut remaining = self.copies;
        loop {
            let chunk = remaining.min(MAX_P_SETS);
            out.extend_from_slice(format!("P{chunk}\n").as_bytes());
            remaining -= chunk;
            if remaining == 0 {
                return Ok(());
            }
        }
    }

    fn end_job(&mut self, _out: &mut Vec<u8>) -> Result<(), Error> {
        Ok(())
    }

    fn raw(&mut self, data: &[u8], out: &mut Vec<u8>) -> Result<(), Error> {
        self.labels.raw();
        // The allow-list runs whatever the page state: an element inside a page is a
        // fragment, anything else is a whole raw job. `out` is untouched on refusal.
        let scope = if self.page_width_dots.is_some() {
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
    use reyin_model::device::DarknessRange;
    use reyin_model::options::{LabelMode, MediaTracking};
    use reyin_model::testing::test_profile;

    use super::*;
    use crate::EplDriver;
    use reyin_model::driver::Driver;

    #[allow(clippy::unwrap_used)]
    fn page(width: u32, length: u32, index: u32) -> PageSetup {
        let mut profile = test_profile();
        profile.driver = "epl".into();
        profile.ranges.darkness = DarknessRange {
            min: 0,
            max: 100,
            default: 50,
            native_min: 0,
            native_max: 15,
        };
        let options = reyin_model::options::PrintOptions {
            media_size: Some(reyin_model::media::MediaSize {
                width: reyin_model::units::Um::from_mm(100),
                length: Some(reyin_model::units::Um::from_mm(150)),
            }),
            ..Default::default()
        }
        .resolve(&EplDriver.capabilities(&profile))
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
        let mut encoder = EplDriver.new_job(profile, &setup).unwrap();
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
    fn epl_profile(driver_options: serde_json::Value) -> reyin_model::device::DeviceProfile {
        let mut profile = test_profile();
        profile.driver = "epl".into();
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
        let profile = epl_profile(serde_json::json!({}));
        let page = page(384, 128, 0);
        let out = encode(&profile, &page, &[], 1);
        let text = String::from_utf8(out).unwrap();
        assert_eq!(text, "N\nq384\nQ128,16\nS4\nD8\nZT\nR0,0\nOD\nP1\n");
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn continuous_mark_and_cutter_modes() {
        let profile = epl_profile(serde_json::json!({}));
        let mut continuous = page(8, 1, 0);
        continuous.options.media_tracking = MediaTracking::Continuous;
        continuous.options.label_mode = LabelMode::CutterDelayed;
        let out = encode(&profile, &continuous, &[], 1);
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("Q1,0\n"), "{text}");
        assert!(text.contains("ODCb\n"), "{text}");

        let mut mark = page(8, 1, 0);
        mark.options.media_tracking = MediaTracking::Mark;
        mark.options.label_mode = LabelMode::Cutter;
        mark.options.cut_every = Some(2);
        let out = encode(&profile, &mark, &[], 1);
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("Q1,B24+0\n"), "{text}");
        assert!(text.contains("ODC2\n"), "{text}");
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn gap_and_mark_offsets_use_q_p3() {
        let profile = epl_profile(serde_json::json!({}));
        let mut p = page(8, 1, 0);
        // 1 mm = 8 dots at 203 dpi.
        p.options.tear_offset = reyin_model::units::Um::from_mm(1);
        let out = encode(&profile, &p, &[], 1);
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("Q1,16+8\n"), "{text}");

        p.options.media_tracking = MediaTracking::Mark;
        let out = encode(&profile, &p, &[], 1);
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("Q1,B24+8\n"), "{text}");

        p.options.media_tracking = MediaTracking::Continuous;
        let out = encode(&profile, &p, &[], 1);
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("Q1,0+8\n"), "{text}");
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
        let profile = epl_profile(serde_json::json!({"bitmap_polarity": "zero-is-black"}));
        let page = page(16, 1, 0);
        let out = encode(&profile, &page, &[band], 1);
        let at = out.windows(2).position(|w| w == [0x57, 0xFF]).unwrap();
        assert_eq!(&out[at..at + 2], &[0x57, 0xFF]);

        let profile = epl_profile(serde_json::json!({"bitmap_polarity": "one-is-black"}));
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
            ("zero-is-black", [0x7F, 0xFF]), // inverted: dot 0, padding 1 (white)
            ("one-is-black", [0x80, 0x00]),  // padding stays 0 (white)
        ] {
            let profile = epl_profile(serde_json::json!({"bitmap_polarity": option}));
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
    fn copies_repeat_p_without_resending_raster() {
        let raster = [0u8; 1];
        let band = RasterBand {
            y: 0,
            rows: 1,
            width: 8,
            stride: 1,
            data: &raster,
        };
        let profile = epl_profile(serde_json::json!({}));
        let page = page(8, 1, 0);
        let out = encode(&profile, &page, &[band], 5);
        assert!(out.ends_with(b"P5\n"), "{}", String::from_utf8_lossy(&out));

        // 70000 copies: one P65535 followed by one P4465, one raster sent.
        let out = encode(&profile, &page, &[band], 70_000);
        let text = String::from_utf8_lossy(&out);
        assert_eq!(text.matches("GW0,0,1,1,").count(), 1, "{text}");
        assert!(text.ends_with("P65535\nP4465\n"), "{text}");
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn offsets_shift_gw_coordinates() {
        let profile = epl_profile(serde_json::json!({}));
        let mut p = page(203, 37, 0);
        p.options.media_top_offset = reyin_model::units::Um::from_mm(1); // 8 dots
        p.options.media_left_offset = reyin_model::units::Um::from_mm(5); // 40 dots
        let out = encode(
            &profile,
            &p,
            &[RasterBand {
                y: 4,
                rows: 1,
                width: 8,
                stride: 1,
                data: &[0],
            }],
            1,
        );
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("GW40,12,1,1,"), "{text}");
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn line_mode_restores_page_mode() {
        let profile = epl_profile(serde_json::json!({"line_mode": true}));
        let page = page(8, 1, 0);
        let out = encode(&profile, &page, &[], 1);
        assert!(out.starts_with(b"\x1bEPL2\nN\n"), "{out:02X?}");
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn raw_passthrough_appends_checked_bytes_and_refuses_the_rest() {
        let profile = epl_profile(serde_json::json!({}));
        let p = page(8, 1, 0);
        let setup = JobSetup {
            job: reyin_model::ids::JobId::new(),
            options: p.options.clone(),
            copies: 1,
            pages: None,
            title: "raw".into(),
        };
        let mut encoder = EplDriver.new_job(&profile, &setup).unwrap();
        let mut out = Vec::new();
        encoder.begin_job(&mut out).unwrap();
        // A full raw job (no page) passes bytes through unchanged.
        let raw = b"q203\nQ812,16\nA20,20,0,3,1,1,N,\"hi\"\nP1\n";
        encoder.raw(raw, &mut out).unwrap();
        assert!(out.ends_with(raw));
        // Inside a page, raw bytes land exactly where the element sits (before P).
        out.clear();
        encoder.begin_page(&p, &mut out).unwrap();
        let before = out.len();
        encoder.raw(b"A0,0,0,3,1,1,N,\"raw\"\n", &mut out).unwrap();
        assert!(out.len() > before);
        assert!(out.ends_with(b"A0,0,0,3,1,1,N,\"raw\"\n"));
        // A payload off the allow-list is refused whole and nothing is written (DRV-10).
        let before = out.clone();
        let error = encoder.raw(b"FK\"F\"\n", &mut out).unwrap_err();
        assert_eq!(error.code, ErrorCode::EUnsupportedOption);
        assert_eq!(out, before);
    }

    #[test]
    fn page_dimensions_are_limited() {
        let profile = epl_profile(serde_json::json!({}));
        let mut encoder = {
            let p = page(8, 1, 0);
            let setup = JobSetup {
                job: reyin_model::ids::JobId::new(),
                options: p.options.clone(),
                copies: 1,
                pages: None,
                title: "t".into(),
            };
            EplDriver.new_job(&profile, &setup).unwrap()
        };
        let p = page(MAX_DOTS + 1, 1, 0);
        let error = encoder.begin_page(&p, &mut Vec::new()).unwrap_err();
        assert_eq!(error.code, ErrorCode::EInvalidDocument);
        let ok = page(MAX_DOTS, 1, 0);
        encoder.begin_page(&ok, &mut Vec::new()).unwrap();
    }

    #[test]
    fn zero_width_bands_are_ignored_and_bad_shapes_rejected() {
        let profile = epl_profile(serde_json::json!({}));
        let p = page(8, 1, 0);
        let setup = JobSetup {
            job: reyin_model::ids::JobId::new(),
            options: p.options.clone(),
            copies: 1,
            pages: None,
            title: "t".into(),
        };
        let mut encoder = EplDriver.new_job(&profile, &setup).unwrap();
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

    #[test]
    fn bands_outside_the_open_page_are_rejected() {
        let profile = epl_profile(serde_json::json!({}));
        let p = page(16, 8, 0);
        let setup = JobSetup {
            job: reyin_model::ids::JobId::new(),
            options: p.options.clone(),
            copies: 1,
            pages: None,
            title: "t".into(),
        };
        let mut encoder = EplDriver.new_job(&profile, &setup).unwrap();
        // No page is open yet.
        let band = RasterBand {
            y: 0,
            rows: 1,
            width: 8,
            stride: 1,
            data: &[0],
        };
        let error = encoder.band(&band, &mut Vec::new()).unwrap_err();
        assert_eq!(error.code, ErrorCode::EInvalidDocument);

        encoder.begin_page(&p, &mut Vec::new()).unwrap();
        // Wider than the page.
        let wide = RasterBand {
            width: 17,
            stride: 3,
            ..band
        };
        let error = encoder.band(&wide, &mut Vec::new()).unwrap_err();
        assert_eq!(error.code, ErrorCode::EInvalidDocument);
        // Extends past the page length.
        let tall = RasterBand {
            y: 7,
            rows: 2,
            ..band
        };
        let error = encoder.band(&tall, &mut Vec::new()).unwrap_err();
        assert_eq!(error.code, ErrorCode::EInvalidDocument);
        // A band that fits after the image offsets still encodes.
        encoder.begin_page(&p, &mut Vec::new()).unwrap();
        encoder.band(&band, &mut Vec::new()).unwrap();
        // After end_page the page is closed again.
        encoder.end_page(&p, &mut Vec::new()).unwrap();
        let error = encoder.band(&band, &mut Vec::new()).unwrap_err();
        assert_eq!(error.code, ErrorCode::EInvalidDocument);
    }

    #[test]
    fn offsets_push_bands_outside_the_page() {
        let profile = epl_profile(serde_json::json!({}));
        let mut p = page(48, 16, 0);
        // 5 mm right / 1 mm down at 203 dpi: 40 dots left, 8 dots top.
        p.options.media_left_offset = reyin_model::units::Um::from_mm(5);
        p.options.media_top_offset = reyin_model::units::Um::from_mm(1);
        let setup = JobSetup {
            job: reyin_model::ids::JobId::new(),
            options: p.options.clone(),
            copies: 1,
            pages: None,
            title: "t".into(),
        };
        let mut encoder = EplDriver.new_job(&profile, &setup).unwrap();
        encoder.begin_page(&p, &mut Vec::new()).unwrap();
        // 40 + 9 dots wide exceeds the 48-dot page.
        let data = [0u8; 2];
        let band = RasterBand {
            y: 0,
            rows: 1,
            width: 9,
            stride: 2,
            data: &data,
        };
        let error = encoder.band(&band, &mut Vec::new()).unwrap_err();
        assert_eq!(error.code, ErrorCode::EInvalidDocument);
        // 8 + 8 + 1 rows exceeds the 16-dot page length.
        let tall = RasterBand {
            y: 8,
            rows: 1,
            width: 8,
            stride: 1,
            data: &[0],
        };
        let error = encoder.band(&tall, &mut Vec::new()).unwrap_err();
        assert_eq!(error.code, ErrorCode::EInvalidDocument);
    }

    #[test]
    fn cut_every_outside_one_to_255_is_rejected() {
        let profile = epl_profile(serde_json::json!({}));
        for every in [0, 256, 70_000] {
            let mut p = page(8, 1, 0);
            p.options.label_mode = LabelMode::Cutter;
            p.options.cut_every = Some(every);
            let setup = JobSetup {
                job: reyin_model::ids::JobId::new(),
                options: p.options.clone(),
                copies: 1,
                pages: None,
                title: "t".into(),
            };
            let mut encoder = EplDriver.new_job(&profile, &setup).unwrap();
            let error = encoder.begin_page(&p, &mut Vec::new()).unwrap_err();
            assert_eq!(error.code, ErrorCode::EInvalidDocument, "cut_every {every}");
            // settings_commands uses the same line and rejects too.
            let error = EplDriver
                .settings_commands(&profile, &p.options, &mut Vec::new())
                .unwrap_err();
            assert_eq!(error.code, ErrorCode::EInvalidDocument, "cut_every {every}");
        }
        // In-range values still encode.
        let mut p = page(8, 1, 0);
        p.options.label_mode = LabelMode::Cutter;
        p.options.cut_every = Some(255);
        let setup = JobSetup {
            job: reyin_model::ids::JobId::new(),
            options: p.options.clone(),
            copies: 1,
            pages: None,
            title: "t".into(),
        };
        let mut encoder = EplDriver.new_job(&profile, &setup).unwrap();
        let mut out = Vec::new();
        encoder.begin_page(&p, &mut out).unwrap();
        assert!(
            String::from_utf8_lossy(&out).contains("ODC255\n"),
            "{out:02X?}"
        );
    }

    #[test]
    fn page_length_window_above_max_dots_is_rejected() {
        // The protocol's `Q` accepts up to 65535 dots, but the encoder only
        // carries 8192 (the emulator-page limit), so the whole 8193–65535
        // window must fail at encode time, not just MAX_DOTS + 1.
        let profile = epl_profile(serde_json::json!({}));
        for length in [MAX_DOTS + 1, 9_000, 65_535] {
            let p = page(8, length, 0);
            let setup = JobSetup {
                job: reyin_model::ids::JobId::new(),
                options: p.options.clone(),
                copies: 1,
                pages: None,
                title: "t".into(),
            };
            let mut encoder = EplDriver.new_job(&profile, &setup).unwrap();
            let error = encoder.begin_page(&p, &mut Vec::new()).unwrap_err();
            assert_eq!(error.code, ErrorCode::EInvalidDocument, "length {length}");
        }
    }
}
