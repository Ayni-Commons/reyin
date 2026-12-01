//! The per-job ZPL encoder: page framing, graphic fields, copies.

use reyin_model::device::DarknessRange;
use reyin_model::driver::RawScope;
use reyin_model::options::{LabelMode, MediaTracking, PrintMethod};
use reyin_model::raster::{JobSetup, PageSetup, RasterBand};
use reyin_model::units::Um;
use reyin_model::{Error, ErrorCode};

use crate::encode::Compression;

/// Per-job encoder state (see `Driver::new_job`).
pub(crate) struct ZplJobEncoder {
    /// The raw allow-list for this printer's profile (`Driver::raw_filter(profile)`),
    /// the encoder's last line of defence; `None` refuses raw (fail closed).
    raw_filter: Option<reyin_model::driver::RawFilter>,
    compression: Compression,
    use_native_copies: bool,
    copies: u32,
    darkness: DarknessRange,
    darkness_baseline_pct: u8,
    speed_min_x10: i32,
    speed_max_x10: i32,
    page_open: bool,
    /// Page and copies model behind `physical_labels` (DRV-9).
    labels: reyin_model::driver::LabelCounter,
}

impl ZplJobEncoder {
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
        compression: Compression,
        use_native_copies: bool,
        setup: &JobSetup,
        darkness: DarknessRange,
        speed_min_x10: i32,
        speed_max_x10: i32,
    ) -> Self {
        Self {
            raw_filter: None,
            compression,
            use_native_copies,
            copies: setup.copies,
            darkness,
            darkness_baseline_pct: setup.options.darkness_pct,
            speed_min_x10,
            speed_max_x10,
            labels: reyin_model::driver::LabelCounter::new(if use_native_copies {
                setup.copies
            } else {
                1
            }),
            page_open: false,
        }
    }

    /// Speed in whole ips, clamped to the profile range and ZPL's 1..=14.
    fn speed_ips(&self, speed_x10: u16) -> u32 {
        let min = (self.speed_min_x10.div_euclid(10)
            + i32::from(self.speed_min_x10.rem_euclid(10) != 0))
        .clamp(1, 14);
        let max = self.speed_max_x10.div_euclid(10).clamp(1, 14).max(min);
        ((i32::from(speed_x10) + 9) / 10).clamp(min, max) as u32
    }

    /// `^MD` value: native darkness of the page relative to the job's stored
    /// baseline, or `None` when the page uses that baseline.
    fn darkness_relative(&self, darkness_pct: u8) -> Option<i32> {
        let relative = self.darkness.to_native(darkness_pct)
            - self.darkness.to_native(self.darkness_baseline_pct);
        (relative != 0).then_some(relative)
    }
}

/// Micrometres to dots at `dpi`.
fn um_to_dots(um: Um, dpi: u16) -> i64 {
    i64::from(um.0) * i64::from(dpi) / 25_400
}

fn tracking_code(t: MediaTracking) -> char {
    match t {
        MediaTracking::Gap => 'Y',
        MediaTracking::Mark => 'M',
        MediaTracking::Continuous => 'N',
    }
}

fn method_code(m: PrintMethod) -> char {
    match m {
        PrintMethod::DirectThermal => 'D',
        PrintMethod::ThermalTransfer => 'T',
    }
}

fn mode_code(m: LabelMode) -> char {
    match m {
        LabelMode::TearOff => 'T',
        LabelMode::PeelOff => 'P',
        LabelMode::Cutter => 'C',
        LabelMode::CutterDelayed => 'D',
        LabelMode::Rewind => 'R',
        LabelMode::Applicator => 'A',
        LabelMode::Kiosk => 'K',
    }
}

impl reyin_model::driver::JobEncoder for ZplJobEncoder {
    fn physical_labels(&self) -> reyin_model::driver::PhysicalLabels {
        self.labels.total()
    }

    fn physical_labels_for(&self, pages: u32) -> reyin_model::driver::PhysicalLabels {
        self.labels.labels_for(pages)
    }

    fn begin_job(&mut self, _out: &mut Vec<u8>) -> Result<(), Error> {
        if self.use_native_copies && self.copies > 99_999 {
            return Err(Error::new(
                ErrorCode::EInvalidDocument,
                format!("native copy count {} exceeds 99999", self.copies),
            ));
        }
        self.page_open = false;
        // ZPL is page-scoped: nothing before the first page.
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
        let opts = &page.options;
        let mut s = format!("^XA^PW{}^LL{}^LH0,0", page.width.0, page.length.0);
        // Written on every page, zero included: a raw job may set reverse print, mirror
        // and the label shifts, and the printer keeps them, so the driver resets what it
        // does not use.
        s.push_str("^LRN^PMN");
        let top = um_to_dots(opts.media_top_offset, page.dpi.y).clamp(-120, 120);
        s.push_str(&format!("^LT{top}"));
        let left = um_to_dots(opts.media_left_offset, page.dpi.x).clamp(-9999, 9999);
        // ^LS shifts left for positive values; our offset shifts right.
        s.push_str(&format!("^LS{}", -left));
        s.push_str(&format!(
            "^MN{}^MT{}^MM{}^PR{}",
            tracking_code(opts.media_tracking),
            method_code(opts.print_method),
            mode_code(opts.label_mode),
            self.speed_ips(opts.speed_ips_x10),
        ));
        if let Some(relative) = self.darkness_relative(opts.darkness_pct) {
            s.push_str(&format!("^MD{relative}"));
        }
        s.push_str("^PON");
        out.extend_from_slice(s.as_bytes());
        self.page_open = true;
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
            packed.extend_from_slice(&row[..stride]);
            *packed.last_mut().expect("nonzero packed row") &= last_mask;
        }
        let total = packed.len();
        let encoded = self.compression.encode(&packed);
        out.extend_from_slice(
            format!(
                "^FO0,{}^GF{},{total},{total},{stride},{encoded}^FS",
                band.y,
                self.compression.field_kind(),
            )
            .as_bytes(),
        );
        Ok(())
    }

    fn end_page(&mut self, _page: &PageSetup, out: &mut Vec<u8>) -> Result<(), Error> {
        if self.use_native_copies {
            out.extend_from_slice(format!("^PQ{},0,1,Y^XZ", self.copies.max(1)).as_bytes());
        } else {
            out.extend_from_slice(b"^PQ1^XZ");
        }
        self.page_open = false;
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
