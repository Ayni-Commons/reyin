//! The per-job lw4 encoder: page headers (`ESC B`/`ESC D`/`ESC L`/mode/density),
//! `SYN`/`ETB` raster lines, `ESC E` form feeds, raw passthrough.

use reyin_model::driver::RawScope;
use reyin_model::options::{MediaTracking, ResolvedOptions, Roll};
use reyin_model::raster::{PageSetup, RasterBand};
use reyin_model::units::Um;
use reyin_model::{Error, ErrorCode};

use crate::{MAX_BYTES_PER_ROW, MAX_DOT_TAB_BYTES, MAX_LABEL_LENGTH_DOTS};

/// The density command for a darkness percent: four fixed steps.
fn density_command(darkness_pct: u8) -> [u8; 2] {
    match darkness_pct {
        0..=24 => [0x1B, 0x63],  // ESC c: light
        25..=49 => [0x1B, 0x64], // ESC d: medium
        50..=74 => [0x1B, 0x65], // ESC e: normal
        _ => [0x1B, 0x67],       // ESC g: dark
    }
}

/// The Twin Turbo roll-selector byte for `ESC q`, if a selector is needed.
fn roll_selector(roll: Roll) -> Result<Option<u8>, Error> {
    match roll {
        Roll::Main => Ok(None),
        Roll::Auto => Ok(Some(0x30)),
        Roll::Index(0) => Ok(Some(0x31)),
        Roll::Index(1) => Ok(Some(0x32)),
        Roll::Index(n) => Err(Error::new(
            ErrorCode::EUnsupportedOption,
            format!("dymo lw4 printers have at most two rolls (roll index {n})"),
        )),
    }
}

/// Run-length encode one row as ETB control bytes. Returns `None` when the row
/// contains a byte other than `0x00` or `0xFF`, which the ETB scheme cannot
/// represent (each control byte is a colour bit plus a run length of one
/// colour: white `0x00` or black `0xFF`).
fn etb_encode(row: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < row.len() {
        let colour = match row[i] {
            0x00 => 0u8,
            0xFF => 0x80,
            _ => return None,
        };
        let mut len = 1usize;
        while i + len < row.len() && row[i + len] == row[i] && len < 128 {
            len += 1;
        }
        out.push(colour | (len as u8 - 1));
        i += len;
    }
    Some(out)
}

/// Emit one packed row, choosing `ETB` only when it is shorter on the wire.
fn emit_row(out: &mut Vec<u8>, packed: &[u8]) {
    match etb_encode(packed) {
        Some(runs) if runs.len() < packed.len() => {
            out.push(0x17); // ETB
            out.extend_from_slice(&runs);
        }
        _ => {
            out.push(0x16); // SYN
            out.extend_from_slice(packed);
        }
    }
}

/// Per-job encoder state (see `Driver::new_job`).
pub(crate) struct DymoJobEncoder {
    /// The raw allow-list for this printer's profile (`Driver::raw_filter(profile)`),
    /// the encoder's last line of defence; `None` refuses raw (fail closed).
    raw_filter: Option<reyin_model::driver::RawFilter>,
    /// Print head width in dots, from the profile (already clamped to the
    /// protocol maximum).
    head_width_dots: u32,
    /// Longest label the profile allows, for the `ESC L` bound on continuous stock.
    max_length: Um,
    page_open: bool,
    /// Width of the open page in dots (`None` between pages), so `band` can
    /// reject rows whose byte count would desynchronize the `ESC D` framing.
    page_width_dots: Option<u32>,
    /// Rows already emitted for the open page, so `band` can place bands at
    /// their `y` and reject overlapping bands.
    next_row: u64,
    /// Page and copies model behind `physical_labels` (DRV-9).
    labels: reyin_model::driver::LabelCounter,
}

impl DymoJobEncoder {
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

    pub(crate) fn new(head_width_dots: u32, max_length: Um) -> Self {
        Self {
            raw_filter: None,
            head_width_dots,
            max_length,
            page_open: false,
            page_width_dots: None,
            labels: reyin_model::driver::LabelCounter::new(1),
            next_row: 0,
        }
    }

    /// The per-page header block. `bytes_per_row` and `label_length` are
    /// already validated. Returns the page's dot tab so `band` knows the rows
    /// are left-aligned (the dot tab shifts them on the printer).
    fn header(
        &self,
        page: &PageSetup,
        opts: &ResolvedOptions,
        out: &mut Vec<u8>,
    ) -> Result<(), Error> {
        // Dot tab: left offset in whole bytes. Negative offsets are not
        // representable and clamp at the left edge.
        let left_dots = crate::um_to_dots(opts.media_left_offset, page.dpi.x);
        let dot_tab = (left_dots / 8) as u32;
        if dot_tab > MAX_DOT_TAB_BYTES {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!(
                    "left offset {} is {} dot-tab bytes, at most {}",
                    opts.media_left_offset.0, dot_tab, MAX_DOT_TAB_BYTES
                ),
            ));
        }
        if dot_tab > 0 {
            out.extend_from_slice(&[0x1B, 0x42, dot_tab as u8]);
        }
        let width = page.width.0;
        let bytes_per_row = width.div_ceil(8);
        if bytes_per_row > MAX_BYTES_PER_ROW {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!(
                    "page width {width} dots is {bytes_per_row} bytes per line, at most {MAX_BYTES_PER_ROW}"
                ),
            ));
        }
        out.extend_from_slice(&[0x1B, 0x44, bytes_per_row as u8]);
        let label_length = self.label_length(page, opts)?;
        out.extend_from_slice(&[0x1B, 0x4C, (label_length >> 8) as u8, label_length as u8]);
        // Print mode: text (300x300) or graphics (300x600). lw4 has no other
        // modes, so anything else fails closed instead of mis-encoding.
        let mode = match (page.dpi.x, page.dpi.y) {
            (300, 300) => [0x1B, 0x68],
            (300, 600) => [0x1B, 0x69],
            _ => {
                return Err(Error::new(
                    ErrorCode::EUnsupportedOption,
                    format!(
                        "dymo lw4 supports only 300x300 or 300x600 dpi pages, got {}x{}",
                        page.dpi.x, page.dpi.y
                    ),
                ));
            }
        };
        out.extend_from_slice(&mode);
        out.extend_from_slice(&density_command(opts.darkness_pct));
        if let Some(selector) = roll_selector(opts.roll)? {
            out.extend_from_slice(&[0x1B, 0x71, selector]);
        }
        Ok(())
    }

    /// The `ESC L` value for a page: the page length for sized media, the
    /// profile maximum (the longest line count before top-of-form) for
    /// continuous stock. Both bounded by the u16 field.
    fn label_length(&self, page: &PageSetup, opts: &ResolvedOptions) -> Result<u32, Error> {
        let length = if opts.media_tracking == MediaTracking::Continuous {
            self.max_length
                .to_dots(page.dpi.y)
                .0
                .min(MAX_LABEL_LENGTH_DOTS)
        } else {
            page.length.0
        };
        if length == 0 || length > MAX_LABEL_LENGTH_DOTS {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!("label length {length} dots is outside 1..={MAX_LABEL_LENGTH_DOTS}"),
            ));
        }
        Ok(length)
    }
}

impl reyin_model::driver::JobEncoder for DymoJobEncoder {
    fn physical_labels(&self) -> reyin_model::driver::PhysicalLabels {
        self.labels.total()
    }

    fn physical_labels_for(&self, pages: u32) -> reyin_model::driver::PhysicalLabels {
        self.labels.labels_for(pages)
    }

    fn begin_job(&mut self, out: &mut Vec<u8>) -> Result<(), Error> {
        // Reset once per job.
        out.extend_from_slice(&[0x1B, 0x40]);
        self.page_open = false;
        self.page_width_dots = None;
        self.next_row = 0;
        Ok(())
    }

    fn begin_page(&mut self, page: &PageSetup, out: &mut Vec<u8>) -> Result<(), Error> {
        self.labels.page();
        if page.width.0 == 0 || page.width.0 > self.head_width_dots {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!(
                    "page width {} dots exceeds the {}-dot print head",
                    page.width.0, self.head_width_dots
                ),
            ));
        }
        self.header(page, &page.options, out)?;
        self.page_open = true;
        self.page_width_dots = Some(page.width.0);
        self.next_row = 0;
        Ok(())
    }

    fn band(&mut self, band: &RasterBand<'_>, out: &mut Vec<u8>) -> Result<(), Error> {
        band.validate()?;
        if band.width == 0 {
            return Ok(());
        }
        // lw4 rows carry no per-command geometry: the printer reads each row as
        // exactly the `ESC D` byte count, so a band that does not continue the
        // open page's raster would desynchronize the stream.
        let page_width = match self.page_width_dots {
            Some(width) => width,
            None => {
                return Err(Error::new(
                    ErrorCode::EInvalidDocument,
                    "raster band outside an open page",
                ));
            }
        };
        if band.width != page_width {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!(
                    "band width {} dots does not match the open page's {} dots",
                    band.width, page_width
                ),
            ));
        }
        let band_y = u64::from(band.y);
        if band_y < self.next_row {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!(
                    "band starts at row {} but rows up to {} were already sent",
                    band.y, self.next_row
                ),
            ));
        }
        let stride = RasterBand::min_stride(band.width);
        let last_mask = if band.width.is_multiple_of(8) {
            u8::MAX
        } else {
            u8::MAX << (8 - band.width % 8)
        };
        // Rows the band skips are real label height: emit them as blank rows
        // so the page prints at the band's y offset.
        let gap = band_y - self.next_row;
        if gap > 0 {
            let blank = vec![0x00; stride];
            for _ in 0..gap {
                emit_row(out, &blank);
            }
        }
        for row in band.data.chunks_exact(band.stride) {
            let row = &row[..stride];
            // Padding bits beyond the page width must be white (0).
            let mut packed = row.to_vec();
            *packed.last_mut().expect("nonzero stride") &= last_mask;
            emit_row(out, &packed);
        }
        self.next_row = band_y + u64::from(band.rows);
        Ok(())
    }

    fn end_page(&mut self, _page: &PageSetup, out: &mut Vec<u8>) -> Result<(), Error> {
        // Form feed to the next label's top-of-form.
        out.extend_from_slice(&[0x1B, 0x45]);
        self.page_open = false;
        self.page_width_dots = None;
        self.next_row = 0;
        Ok(())
    }

    fn end_job(&mut self, _out: &mut Vec<u8>) -> Result<(), Error> {
        // No trailing status request: confirmation is `None` (see the crate
        // spec) and an unread `ESC A` reply would linger in the USB buffer.
        Ok(())
    }

    fn raw(&mut self, data: &[u8], out: &mut Vec<u8>) -> Result<(), Error> {
        self.labels.raw();
        // The allow-list runs whatever the page state: inside a page the stream is
        // raster lines, so an element is a fragment and may carry nothing; outside a
        // page the whole payload is a job. `out` is untouched on refusal.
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
    use reyin_model::ids::JobId;
    use reyin_model::options::{MediaTracking, PrintOptions};
    use reyin_model::raster::JobSetup;
    use reyin_model::testing::test_profile;
    use reyin_model::units::Dpi;

    use super::*;
    use crate::DymoDriver;
    use reyin_model::driver::{Driver, JobEncoder};

    fn lw450_profile(driver_options: serde_json::Value) -> reyin_model::device::DeviceProfile {
        let mut profile = test_profile();
        profile.driver = "dymo".into();
        profile.driver_options = driver_options;
        profile.media.resolutions = vec![Dpi::square(300), Dpi { x: 300, y: 600 }];
        profile.media.max_width_dots = 672;
        profile.media.max_length = Um::from_mm(990);
        profile
    }

    #[allow(clippy::unwrap_used)]
    fn page(
        profile: &reyin_model::device::DeviceProfile,
        width: u32,
        length: u32,
        index: u32,
    ) -> PageSetup {
        let options = PrintOptions {
            media_size: Some(reyin_model::media::MediaSize {
                width: Um::from_mm(28),
                length: Some(Um::from_mm(89)),
            }),
            ..Default::default()
        }
        .resolve(&DymoDriver.capabilities(profile))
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
            job: JobId::new(),
            options: page.options.clone(),
            copies,
            pages: Some(1),
            title: "t".into(),
        };
        let mut encoder = DymoDriver.new_job(profile, &setup).unwrap();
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

    #[test]
    #[allow(clippy::unwrap_used)]
    fn page_header_bytes_match_the_spec() {
        let profile = lw450_profile(serde_json::json!({}));
        let p = page(&profile, 331, 1051, 0);
        let out = encode(&profile, &p, &[], 1);
        // ESC @ reset, ESC D 42, ESC L 0x041B (1051), ESC h text mode, ESC e normal.
        assert_eq!(
            out,
            [
                &[0x1B, 0x40][..],
                &[0x1B, 0x44, 42][..],
                &[0x1B, 0x4C, 0x04, 0x1B][..],
                &[0x1B, 0x68][..],
                &[0x1B, 0x65][..],
                &[0x1B, 0x45][..],
            ]
            .concat()
        );
    }

    #[test]
    fn density_maps_four_steps() {
        let cases = [
            (0, [0x1B, 0x63]),
            (24, [0x1B, 0x63]),
            (25, [0x1B, 0x64]),
            (49, [0x1B, 0x64]),
            (50, [0x1B, 0x65]),
            (74, [0x1B, 0x65]),
            (75, [0x1B, 0x67]),
            (100, [0x1B, 0x67]),
        ];
        for (pct, want) in cases {
            assert_eq!(density_command(pct), want, "{pct}%");
        }
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn graphics_mode_and_dot_tab_and_roll_are_emitted() {
        let profile = lw450_profile(serde_json::json!({}));
        let mut p = page(&profile, 336, 10, 0);
        p.dpi = Dpi { x: 300, y: 600 };
        p.options.media_left_offset = Um::from_mm(2); // 24 dots = 3 bytes at 300 dpi
        p.options.roll = Roll::Index(1);
        let out = encode(&profile, &p, &[], 1);
        let expected = [
            &[0x1B, 0x40][..],
            &[0x1B, 0x42, 3][..], // ESC B dot tab
            &[0x1B, 0x44, 42][..],
            &[0x1B, 0x4C, 0x00, 0x0A][..],
            &[0x1B, 0x69][..], // ESC i graphics mode
            &[0x1B, 0x65][..],
            &[0x1B, 0x71, 0x32][..], // ESC q right roll
            &[0x1B, 0x45][..],
        ]
        .concat();
        assert_eq!(out, expected);
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn roll_auto_and_unsupported_index() {
        let profile = lw450_profile(serde_json::json!({}));
        let mut p = page(&profile, 8, 1, 0);
        p.options.roll = Roll::Auto;
        let out = encode(&profile, &p, &[], 1);
        assert!(out.windows(3).any(|w| w == [0x1B, 0x71, 0x30]));

        p.options.roll = Roll::Index(2);
        let error = encode_err(&profile, &p);
        assert_eq!(error.code, ErrorCode::EUnsupportedOption);
    }

    #[allow(clippy::unwrap_used)]
    fn encode_err(
        profile: &reyin_model::device::DeviceProfile,
        page: &PageSetup,
    ) -> reyin_model::Error {
        let setup = JobSetup {
            job: JobId::new(),
            options: page.options.clone(),
            copies: 1,
            pages: Some(1),
            title: "t".into(),
        };
        let mut encoder = DymoDriver.new_job(profile, &setup).unwrap();
        encoder.begin_page(page, &mut Vec::new()).unwrap_err()
    }

    #[test]
    fn continuous_tracking_sends_the_profile_max_length() {
        let mut profile = lw450_profile(serde_json::json!({}));
        profile
            .features
            .insert(reyin_model::capabilities::Features::CONTINUOUS);
        let mut p = page(&profile, 331, 500, 0);
        p.options.media_tracking = MediaTracking::Continuous;
        let out = encode(&profile, &p, &[], 1);
        // 990 mm at 300 dpi = 11693 dots = 0x2DAD.
        assert!(
            out.windows(4).any(|w| w == [0x1B, 0x4C, 0x2D, 0xAD]),
            "{out:02X?}"
        );
        assert!(out.ends_with(&[0x1B, 0x45]));
    }

    #[test]
    fn syn_and_etb_rows_are_chosen_per_row() {
        assert_eq!(etb_encode(&[0x00; 48]).unwrap().len(), 1);
        assert_eq!(etb_encode(&[0xFF; 48]).unwrap(), vec![0x80 | 47]);
        assert!(etb_encode(&[0xAA; 48]).is_none());
        assert!(etb_encode(&[0xFF, 0x00, 0x7F]).is_none());
        // Runs longer than 128 bytes split.
        let runs = etb_encode(&[0xFF; 200]).unwrap();
        assert_eq!(runs, vec![0xFF, 0x80 | 71]);
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn black_rows_compress_and_mixed_rows_do_not() {
        let profile = lw450_profile(serde_json::json!({}));
        let p = page(&profile, 16, 2, 0);
        let data = [0xFF, 0xFF, 0xAA, 0x55];
        let band = RasterBand {
            y: 0,
            rows: 2,
            width: 16,
            stride: 2,
            data: &data,
        };
        let out = encode(&profile, &p, &[band], 1);
        // Row 0 (FF FF): ETB with one control byte. Row 1 (AA 55): SYN raw.
        let rows_start = out.windows(2).position(|w| w == [0x1B, 0x65]).unwrap() + 2;
        assert_eq!(&out[rows_start..rows_start + 4], &[0x17, 0x81, 0x16, 0xAA]);
        assert_eq!(&out[rows_start + 4..rows_start + 6], &[0x55, 0x1B]);
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn padding_bits_are_white() {
        let profile = lw450_profile(serde_json::json!({}));
        let p = page(&profile, 9, 1, 0);
        let band = RasterBand {
            y: 0,
            rows: 1,
            width: 9,
            stride: 2,
            data: &[0xFF, 0x7F], // 7 padding bits set; must be cleared
        };
        let out = encode(&profile, &p, &[band], 1);
        // 9 dots -> 2 bytes per row; masked row FF 00 is encodable but not
        // shorter than raw, so it goes out as a SYN line.
        let rows_start = out.windows(2).position(|w| w == [0x1B, 0x65]).unwrap() + 2;
        assert_eq!(&out[rows_start..rows_start + 3], &[0x16, 0xFF, 0x00]);
    }

    #[test]
    fn page_dimensions_are_limited() {
        let profile = lw450_profile(serde_json::json!({}));
        let mut too_wide = page(&profile, 673, 1, 0);
        let error = encode_err(&profile, &too_wide);
        assert_eq!(error.code, ErrorCode::EInvalidDocument);
        too_wide.width = reyin_model::units::Dots(0);
        let error = encode_err(&profile, &too_wide);
        assert_eq!(error.code, ErrorCode::EInvalidDocument);
        let too_long = page(&profile, 8, MAX_LABEL_LENGTH_DOTS + 1, 0);
        let error = encode_err(&profile, &too_long);
        assert_eq!(error.code, ErrorCode::EInvalidDocument);
        let max = page(&profile, 672, MAX_LABEL_LENGTH_DOTS, 0);
        let out = encode(&profile, &max, &[], 1);
        assert!(out.windows(4).any(|w| w == [0x1B, 0x4C, 0xFF, 0xFF]));
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn raw_passthrough_rules() {
        let profile = lw450_profile(serde_json::json!({}));
        // A full raw job (no page) that is on the allow-list passes through unchanged.
        let p = page(&profile, 8, 1, 0);
        let setup = JobSetup {
            job: JobId::new(),
            options: p.options.clone(),
            copies: 1,
            pages: None,
            title: "raw".into(),
        };
        let mut encoder = DymoDriver.new_job(&profile, &setup).unwrap();
        let mut out = Vec::new();
        encoder.begin_job(&mut out).unwrap();
        let raw = [0x1B, 0x40, 0x1B, 0x44, 0x02, 0x16, 0x17, 0xFF, 0x17, 0x81];
        encoder.raw(&raw, &mut out).unwrap();
        assert!(out.ends_with(&raw));
        // A bare SYN or ETB, or a command off the list, is refused with `out` untouched.
        let len = out.len();
        for bad in [&[0x16u8, 0x01][..], &[0x1B, 0x41], &[0x41]] {
            let error = encoder.raw(bad, &mut out).unwrap_err();
            assert_eq!(error.code, ErrorCode::EUnsupportedOption);
            assert_eq!(out.len(), len);
        }
        // Inside a page the stream is raster lines: any non-empty body is refused
        // before anything is written, and an empty one is a no-op.
        out.clear();
        encoder.begin_page(&p, &mut out).unwrap();
        let len = out.len();
        for bad in [0x1B, 0x16, 0x17, 0x41] {
            let mut chunk = Vec::new();
            let error = encoder.raw(&[0x41, bad, 0x42], &mut chunk).unwrap_err();
            assert_eq!(error.code, ErrorCode::EUnsupportedOption);
            assert!(chunk.is_empty());
        }
        assert_eq!(out.len(), len);
        encoder.raw(b"", &mut out).unwrap();
        assert_eq!(out.len(), len);
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn zero_width_bands_are_ignored_and_bad_shapes_rejected() {
        let profile = lw450_profile(serde_json::json!({}));
        let p = page(&profile, 8, 1, 0);
        let setup = JobSetup {
            job: JobId::new(),
            options: p.options.clone(),
            copies: 1,
            pages: None,
            title: "t".into(),
        };
        let mut encoder = DymoDriver.new_job(&profile, &setup).unwrap();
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

    /// An encoder with one open page of `width` dots, for band-contract tests.
    #[allow(clippy::unwrap_used)]
    fn encoder_with_page(
        profile: &reyin_model::device::DeviceProfile,
        page: &PageSetup,
    ) -> (Box<dyn JobEncoder>, Vec<u8>) {
        let setup = JobSetup {
            job: JobId::new(),
            options: page.options.clone(),
            copies: 1,
            pages: Some(1),
            title: "t".into(),
        };
        let mut encoder = DymoDriver.new_job(profile, &setup).unwrap();
        let mut out = Vec::new();
        encoder.begin_job(&mut out).unwrap();
        encoder.begin_page(page, &mut out).unwrap();
        (encoder, out)
    }

    #[test]
    fn band_outside_a_page_is_rejected() {
        let profile = lw450_profile(serde_json::json!({}));
        let p = page(&profile, 16, 1, 0);
        let setup = JobSetup {
            job: JobId::new(),
            options: p.options.clone(),
            copies: 1,
            pages: Some(1),
            title: "t".into(),
        };
        let mut encoder = DymoDriver.new_job(&profile, &setup).unwrap();
        let band = RasterBand {
            y: 0,
            rows: 1,
            width: 16,
            stride: 2,
            data: &[0xFF, 0xFF],
        };
        let error = encoder.band(&band, &mut Vec::new()).unwrap_err();
        assert_eq!(error.code, ErrorCode::EInvalidDocument);
    }

    #[test]
    fn band_width_must_match_the_open_page() {
        let profile = lw450_profile(serde_json::json!({}));
        // Page declares 331 dots (42 bytes) via ESC D; a narrower band would
        // emit 2-byte rows into a 42-byte framing and desynchronize the stream.
        let p = page(&profile, 331, 1, 0);
        let (mut encoder, mut out) = encoder_with_page(&profile, &p);
        let len = out.len();
        let band = RasterBand {
            y: 0,
            rows: 1,
            width: 16,
            stride: 2,
            data: &[0xFF, 0xFF],
        };
        let error = encoder.band(&band, &mut out).unwrap_err();
        assert_eq!(error.code, ErrorCode::EInvalidDocument);
        assert_eq!(out.len(), len, "nothing may be written for a rejected band");
    }

    #[test]
    fn band_y_gaps_emit_blank_rows() {
        let profile = lw450_profile(serde_json::json!({}));
        let p = page(&profile, 16, 3, 0);
        let (mut encoder, mut out) = encoder_with_page(&profile, &p);
        // 16 dots = 2 bytes per row; rows 0-1 are skipped. A blank row is
        // ETB 0x01 (two white bytes, run length 2); the black row is ETB 0x81.
        let band = RasterBand {
            y: 2,
            rows: 1,
            width: 16,
            stride: 2,
            data: &[0xFF, 0xFF],
        };
        encoder.band(&band, &mut out).unwrap();
        encoder.end_page(&p, &mut out).unwrap();
        let rows_start = out.windows(2).position(|w| w == [0x1B, 0x65]).unwrap() + 2;
        assert_eq!(
            &out[rows_start..],
            &[0x17, 0x01, 0x17, 0x01, 0x17, 0x81, 0x1B, 0x45]
        );
    }

    #[test]
    fn overlapping_bands_are_rejected() {
        let profile = lw450_profile(serde_json::json!({}));
        let p = page(&profile, 16, 2, 0);
        let (mut encoder, mut out) = encoder_with_page(&profile, &p);
        let band = RasterBand {
            y: 0,
            rows: 1,
            width: 16,
            stride: 2,
            data: &[0xFF, 0xFF],
        };
        encoder.band(&band, &mut out).unwrap();
        // Rewinding to row 0 would print the same line twice.
        let error = encoder.band(&band, &mut Vec::new()).unwrap_err();
        assert_eq!(error.code, ErrorCode::EInvalidDocument);
    }

    #[test]
    fn unsupported_page_dpi_fails_closed() {
        let profile = lw450_profile(serde_json::json!({}));
        for dpi in [
            Dpi { x: 300, y: 450 },
            Dpi { x: 203, y: 203 },
            Dpi { x: 600, y: 600 },
        ] {
            let mut p = page(&profile, 331, 1, 0);
            p.dpi = dpi;
            let error = encode_err(&profile, &p);
            assert_eq!(error.code, ErrorCode::EUnsupportedOption, "{dpi:?}");
        }
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn copies_are_host_side_and_the_encoder_prints_each_page_once() {
        let profile = lw450_profile(serde_json::json!({}));
        let p = page(&profile, 16, 1, 0);
        let data = [0xFF, 0xFF];
        let band = RasterBand {
            y: 0,
            rows: 1,
            width: 16,
            stride: 2,
            data: &data,
        };
        let out = encode(&profile, &p, &[band], 5);
        // Exactly one form feed: the host repeats the page for copies > 1
        // (lw4 has no native copies command).
        assert_eq!(out.windows(2).filter(|w| *w == [0x1B, 0x45]).count(), 1);
    }
}
