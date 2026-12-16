//! TSPL/TSPL2 driver for Reyin: encodes 1-bit rasters as `BITMAP` fields inside
//! `SIZE/GAP/…/PRINT` pages for TSC printers and the large family of TSPL-compatible
//! models (Xprinter, iDPRT, Munbyn, HPRT, generic shipping printers), and parses
//! `ESC ! ?` status bytes and `~!T` model-name replies. Pure code: no I/O.
//!
//! ```
//! use reyin_driver_tspl::TsplDriver;
//! use reyin_model::document::Language;
//! use reyin_model::driver::Driver;
//!
//! let driver = TsplDriver;
//! assert_eq!(driver.id(), "tspl");
//! assert_eq!(driver.language(), Language::Tspl);
//! assert!(driver.status_query().is_some());
//! assert!(driver.probe().is_some());
//! ```
//!
//! Encoding one page (test profile, 203 dpi):
//!
//! ```
//! use reyin_driver_tspl::TsplDriver;
//! use reyin_model::driver::{Driver, JobEncoder};
//! use reyin_model::ids::JobId;
//! use reyin_model::media::MediaSize;
//! use reyin_model::options::PrintOptions;
//! use reyin_model::raster::{JobSetup, PageSetup, RasterBand};
//! use reyin_model::testing::test_profile;
//! use reyin_model::units::{Dots, Um};
//!
//! let driver = TsplDriver;
//! let mut profile = test_profile();
//! profile.driver = "tspl".into();
//! let options = PrintOptions {
//!     media_size: Some(MediaSize { width: Um::from_mm(48), length: Some(Um::from_mm(16)) }),
//!     ..Default::default()
//! }
//! .resolve(&driver.capabilities(&profile))
//! .expect("options resolve");
//! let setup = JobSetup { job: JobId::new(), options: options.clone(), copies: 1, pages: Some(1), title: "demo".into() };
//! let mut encoder = driver.new_job(&profile, &setup).expect("job");
//! let page = PageSetup { index: 0, width: Dots(384), length: Dots(128), dpi: options.resolution, options, last: true };
//! let pixels = [0xFFu8; 48 * 128];
//! let band = RasterBand { y: 0, rows: 128, width: 384, stride: 48, data: &pixels };
//! let mut out = Vec::new();
//! encoder.begin_job(&mut out).unwrap();
//! encoder.begin_page(&page, &mut out).unwrap();
//! encoder.band(&band, &mut out).unwrap();
//! encoder.end_page(&page, &mut out).unwrap();
//! encoder.end_job(&mut out).unwrap();
//! let text = String::from_utf8_lossy(&out);
//! assert!(text.starts_with("SIZE 48.0 mm,16.0 mm\r\n"), "{text}");
//! assert!(text.contains("BITMAP 0,0,48,128,0,"), "{text}");
//! assert!(text.ends_with("PRINT 1,1\r\n"), "{text}");
//! ```
#![forbid(unsafe_code)]

pub mod escape_only;

mod job;
mod raw;
mod status;

use reyin_model::capabilities::{Capabilities, Features, IntRange};
use reyin_model::device::DeviceProfile;
use reyin_model::document::Language;
use reyin_model::driver::{
    Confirmation, Driver, Identity, JobEncoder, ProbeQuery, ReplyFraming, StatusParse, StatusQuery,
};
use reyin_model::options::{LabelMode, MediaTracking, PrintMethod, ResolvedOptions};
use reyin_model::raster::JobSetup;
use reyin_model::units::{Dots, Um};
use reyin_model::{Error, ErrorCode};

use crate::job::Polarity;

/// Widest `SIZE` / longest label the reference emulator (`reyin-sim`) accepts, in dots.
const MAX_DOTS: u32 = 8192;
/// Slowest / fastest `SPEED`, in tenths of an inch per second (1–14 ips). Profiles
/// narrow this; TSPL `SPEED` takes whole ips only.
const SPEED_MIN_X10: i32 = 10;
const SPEED_MAX_X10: i32 = 140;
/// `SHIFT` and tear/peel `OFFSET` adjustment limit, in dots.
const ADJUST_LIMIT_DOTS: i64 = 120;
/// `PRINT 1,n` copy counts above this are rejected (the field is a small integer
/// on most firmware).
const MAX_NATIVE_COPIES: u32 = 99_999;
/// Gap height used for gap tracking unless the profile overrides it (`gap_mm`),
/// in tenths of a millimetre. Die-cut stock for this printer family is usually
/// 2–4 mm; profiles must set the physical gap of the loaded media.
const DEFAULT_GAP_TENTHS_MM: i64 = 20;
/// Black-mark height used for mark tracking unless the profile overrides it
/// (`mark_mm`), in tenths of a millimetre.
const DEFAULT_MARK_TENTHS_MM: i64 = 30;
/// Largest accepted `gap_mm` / `mark_mm` option, in tenths of a millimetre.
const MAX_TRACKING_TENTHS_MM: i64 = 254;
/// Every key `validate_options` understands; anything else in a profile's
/// `driver_options` is a typo or another driver's key and is reported rather
/// than silently dropped.
const KNOWN_DRIVER_OPTION_KEYS: [&str; 8] = [
    "codepage",
    "bitmap_polarity",
    "use_native_copies",
    "cls_per_page",
    "gap_mm",
    "mark_mm",
    "direction",
    "mirror",
];

/// The TSPL/TSPL2 driver (`id() = "tspl"`).
#[derive(Debug, Default, Copy, Clone)]
pub struct TsplDriver;

/// Driver options parsed from the profile's `driver_options` JSON.
#[derive(Debug, Clone)]
struct DriverOptions {
    /// `CODEPAGE` value emitted before the raw elements of a page (never for a pure raster job); empty disables the command.
    codepage: String,
    /// Bitmap polarity of the printer's `BITMAP` command.
    polarity: Polarity,
    /// Emit `PRINT 1,{copies}` instead of letting the host repeat each page.
    use_native_copies: bool,
    /// Emit `CLS` before every page (`true`) or only before the first page (`false`).
    cls_per_page: bool,
    /// `GAP` height for gap tracking, in tenths of a millimetre.
    gap_tenths_mm: i64,
    /// `BLINE` height for mark tracking, in tenths of a millimetre.
    mark_tenths_mm: i64,
    /// `DIRECTION n` feed direction (0 or 1); flip it when output prints rotated 180 degrees.
    direction: u8,
    /// `DIRECTION n,m` mirror flag (0 or 1).
    mirror: u8,
}

impl Default for DriverOptions {
    fn default() -> Self {
        Self {
            codepage: "UTF-8".into(),
            polarity: Polarity::default(),
            use_native_copies: false,
            cls_per_page: true,
            gap_tenths_mm: DEFAULT_GAP_TENTHS_MM,
            mark_tenths_mm: DEFAULT_MARK_TENTHS_MM,
            direction: 0,
            mirror: 0,
        }
    }
}

impl DriverOptions {
    fn parse(value: &serde_json::Value, profile: &DeviceProfile) -> Result<Self, Error> {
        if !value.is_object() {
            return Err(Error::new(
                ErrorCode::EUnsupportedOption,
                "tspl driver_options must be a JSON object",
            ));
        }
        let mut options = Self::default();
        if let Some(v) = value.get("codepage") {
            let s = v.as_str().ok_or_else(|| {
                Error::new(
                    ErrorCode::EUnsupportedOption,
                    format!("tspl codepage must be a string, got {v}"),
                )
            })?;
            if s.bytes().any(|b| !(0x20..=0x7E).contains(&b) || b == b',') {
                return Err(Error::new(
                    ErrorCode::EUnsupportedOption,
                    "tspl codepage must be printable ASCII without commas or control characters",
                ));
            }
            options.codepage = s.to_string();
        }
        options.polarity = match value.get("bitmap_polarity") {
            None => {
                if profile.quirks.inverted_bitmap {
                    Polarity::OneIsBlack
                } else {
                    Polarity::ZeroIsBlack
                }
            }
            Some(v) => {
                let s = v.as_str().ok_or_else(|| {
                    Error::new(
                        ErrorCode::EUnsupportedOption,
                        format!("tspl bitmap_polarity must be a string, got {v}"),
                    )
                })?;
                Polarity::from_option(s).ok_or_else(|| {
                    Error::new(
                        ErrorCode::EUnsupportedOption,
                        format!("unknown tspl bitmap_polarity option {v}"),
                    )
                })?
            }
        };
        let bool_or = |key: &str, default: bool| {
            value
                .get(key)
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(default)
        };
        options.use_native_copies = bool_or("use_native_copies", false);
        options.cls_per_page = bool_or("cls_per_page", true);
        let tracking = |key: &str, default: i64| -> Result<i64, Error> {
            match value.get(key) {
                None => Ok(default),
                Some(v) => {
                    let mm = v.as_f64().ok_or_else(|| {
                        Error::new(
                            ErrorCode::EUnsupportedOption,
                            format!("tspl {key} must be a number, got {v}"),
                        )
                    })?;
                    let tenths = (mm * 10.0).round();
                    if !(1.0..=MAX_TRACKING_TENTHS_MM as f64).contains(&tenths) {
                        return Err(Error::new(
                            ErrorCode::EUnsupportedOption,
                            format!("tspl {key} must be within 0.1 and 25.4 mm, got {v}"),
                        ));
                    }
                    Ok(tenths as i64)
                }
            }
        };
        let flag = |key: &str| -> Result<u8, Error> {
            match value.get(key) {
                None => Ok(0),
                Some(v) => match v.as_u64() {
                    Some(n @ (0 | 1)) => Ok(n as u8),
                    _ => Err(Error::new(
                        ErrorCode::EUnsupportedOption,
                        format!("tspl {key} must be 0 or 1, got {v}"),
                    )),
                },
            }
        };
        options.direction = flag("direction")?;
        options.mirror = flag("mirror")?;
        options.gap_tenths_mm = tracking("gap_mm", DEFAULT_GAP_TENTHS_MM)?;
        options.mark_tenths_mm = tracking("mark_mm", DEFAULT_MARK_TENTHS_MM)?;
        Ok(options)
    }
}

/// Micrometres to dots at `dpi`, rounded half away from zero. Unlike
/// [`reyin_model::units::Um::to_dots`], negative lengths stay negative
/// (tear/peel offsets are signed).
fn um_to_dots(um: Um, dpi: u16) -> i64 {
    let n = i64::from(um.0) * i64::from(dpi);
    if n >= 0 {
        (n + 12_700) / 25_400
    } else {
        -((-n + 12_700) / 25_400)
    }
}

/// Convert `dots` to tenths of a millimetre at `dpi`, choosing the value whose
/// round-trip back to dots is exact when one exists within a few tenths (at
/// 203 dpi every width has one; at 300+ dpi 0.1 mm spans more than one dot, so
/// the nearest value may be off by a dot on the printer).
fn dots_to_tenths_mm(dots: u32, dpi: u16) -> i64 {
    let dpi = i64::from(dpi.max(1));
    let target = i64::from(dots);
    let center = (target * 254 + dpi / 2) / dpi;
    for delta in 0..=5 {
        for g in [center + delta, center - delta] {
            if g >= 0 && (g * dpi + 127) / 254 == target {
                return g;
            }
        }
    }
    center
}

/// Signed variant of [`dots_to_tenths_mm`]: the search runs on the magnitude
/// and the sign is re-applied (OFFSET accepts negative offsets).
fn signed_dots_to_tenths_mm(dots: i64, dpi: u16) -> i64 {
    if dots < 0 {
        -dots_to_tenths_mm((-dots) as u32, dpi)
    } else {
        dots_to_tenths_mm(dots as u32, dpi)
    }
}

/// Format tenths of a millimetre as `mm` with exactly one decimal, always `.`,
/// never locale-dependent (`"48.0"`, `"-2.5"`).
fn mm(tenths: i64) -> String {
    let abs = tenths.unsigned_abs();
    let sign = if tenths < 0 { "-" } else { "" };
    format!("{sign}{}.{digit}", abs / 10, digit = abs % 10)
}

/// Speed in whole ips for `SPEED`, clamped to the profile range and TSPL's 1..=14.
fn speed_ips(speed_min_x10: i32, speed_max_x10: i32, speed_x10: u16) -> u32 {
    let min =
        (speed_min_x10.div_euclid(10) + i32::from(speed_min_x10.rem_euclid(10) != 0)).clamp(1, 14);
    let max = speed_max_x10.div_euclid(10).clamp(1, 14).max(min);
    ((i32::from(speed_x10) + 9) / 10).clamp(min, max) as u32
}

/// The label-mode line: `SET TEAR ON`, `SET PEEL ON` or `SET CUTTER …`.
fn set_line(mode: LabelMode, cut_every: Option<u32>, out: &mut Vec<u8>) {
    match mode {
        LabelMode::TearOff | LabelMode::Kiosk => out.extend_from_slice(b"SET TEAR ON\r\n"),
        LabelMode::PeelOff | LabelMode::Applicator => out.extend_from_slice(b"SET PEEL ON\r\n"),
        LabelMode::Cutter => {
            out.extend_from_slice(format!("SET CUTTER {}\r\n", cut_every.unwrap_or(1)).as_bytes());
        }
        LabelMode::CutterDelayed => out.extend_from_slice(b"SET CUTTER BATCH\r\n"),
        LabelMode::Rewind => out.extend_from_slice(b"SET CUTTER OFF\r\n"),
    }
}

/// Tracking line: `GAP` (gap or continuous) or `BLINE` (mark).
fn tracking_line(options: &DriverOptions, tracking: MediaTracking, out: &mut Vec<u8>) {
    match tracking {
        MediaTracking::Gap => {
            out.extend_from_slice(
                format!("GAP {} mm,0 mm\r\n", mm(options.gap_tenths_mm)).as_bytes(),
            );
        }
        MediaTracking::Mark => {
            out.extend_from_slice(
                format!("BLINE {} mm,0 mm\r\n", mm(options.mark_tenths_mm)).as_bytes(),
            );
        }
        MediaTracking::Continuous => out.extend_from_slice(b"GAP 0 mm,0 mm\r\n"),
    }
}

/// Whether this driver may print values from an untrusted source (spec DRV-6, DRV-8).
///
/// `true` because the driver is raster-only: a value reaches the printer as pixels inside
/// the graphic block and never as a native text, barcode or field command, and the job
/// title is never written. The hostile-value corpus test in `tests/round_trip.rs`
/// (`hostile_corpus`) asserts this constant against the real encoder output; if that test
/// fails, set it to `false`. The emulator runs carry no firmware coverage.
pub const AUTOMATION_SAFE: bool = true;

impl Driver for TsplDriver {
    fn raw_filter(
        &self,
        _profile: &reyin_model::device::DeviceProfile,
    ) -> Option<reyin_model::driver::RawFilter> {
        Some(raw::check_raw)
    }

    fn automation_safe(&self) -> bool {
        AUTOMATION_SAFE
    }

    fn id(&self) -> &'static str {
        "tspl"
    }

    fn language(&self) -> Language {
        Language::Tspl
    }

    fn capabilities(&self, profile: &DeviceProfile) -> Capabilities {
        let speed = profile.ranges.speed_ips_x10;
        let min = speed.min.clamp(SPEED_MIN_X10, SPEED_MAX_X10);
        let max = speed.max.clamp(SPEED_MIN_X10, SPEED_MAX_X10).max(min);
        let dpi_y = profile
            .media
            .resolutions
            .iter()
            .map(|d| d.y)
            .max()
            .unwrap_or(203);
        let max_length_um = i64::from(MAX_DOTS) * 25_400 / i64::from(dpi_y);
        let adjust_limit_um = (ADJUST_LIMIT_DOTS * 25_400 / i64::from(dpi_y)) as i32;
        let clamp_range = |range: Option<IntRange>| {
            range.map(|r| IntRange {
                min: r.min.clamp(-adjust_limit_um, adjust_limit_um),
                max: r.max.clamp(-adjust_limit_um, adjust_limit_um),
                default: r.default.clamp(-adjust_limit_um, adjust_limit_um),
            })
        };
        let mut media_tracking = vec![MediaTracking::Gap, MediaTracking::Mark];
        if profile.features.contains(Features::CONTINUOUS) {
            media_tracking.push(MediaTracking::Continuous);
        }
        Capabilities {
            resolutions: profile.media.resolutions.clone(),
            max_width: Dots(profile.media.max_width_dots.min(MAX_DOTS)),
            min_length: profile.media.min_length,
            max_length: Um(profile.media.max_length.0.min(max_length_um as i32)),
            label_modes: if profile.label_modes.is_empty() {
                vec![LabelMode::TearOff]
            } else {
                profile.label_modes.clone()
            },
            media_tracking,
            print_methods: if profile.print_methods.is_empty() {
                vec![PrintMethod::DirectThermal]
            } else {
                profile.print_methods.clone()
            },
            darkness_pct: IntRange {
                min: profile.ranges.darkness.min,
                max: profile.ranges.darkness.max,
                default: profile.ranges.darkness.default,
            },
            speed_ips_x10: IntRange {
                min,
                max,
                default: speed.default.clamp(min, max),
            },
            tear_offset: clamp_range(profile.ranges.tear_offset_um),
            media_offset: clamp_range(profile.ranges.media_offset_um),
            rolls: profile.rolls.clone(),
            features: profile.features,
            bidirectional: true,
        }
    }

    fn new_job(
        &self,
        profile: &DeviceProfile,
        setup: &JobSetup,
    ) -> Result<Box<dyn JobEncoder>, Error> {
        let options = DriverOptions::parse(&profile.driver_options, profile)?;
        Ok(Box::new(
            job::TsplJobEncoder::new(
                options,
                setup,
                profile.ranges.darkness,
                profile.ranges.speed_ips_x10.min,
                profile.ranges.speed_ips_x10.max,
                profile.media.max_width_dots,
            )
            .with_raw_filter(self.raw_filter(profile)),
        ))
    }

    fn settings_commands(
        &self,
        profile: &DeviceProfile,
        opts: &ResolvedOptions,
        out: &mut Vec<u8>,
    ) -> Result<(), Error> {
        let options = DriverOptions::parse(&profile.driver_options, profile)?;
        // TSPL persists settings once they are sent; there is no separate save command.
        // Continuous stock has no fixed SIZE; the job header sends it per page.
        if let Some(length) = opts.media_size.length {
            let width = um_to_dots(opts.media_size.width, opts.resolution.x) as u32;
            let length = um_to_dots(length, opts.resolution.y) as u32;
            out.extend_from_slice(
                format!(
                    "SIZE {} mm,{} mm\r\n",
                    mm(dots_to_tenths_mm(width, opts.resolution.x)),
                    mm(dots_to_tenths_mm(length, opts.resolution.y))
                )
                .as_bytes(),
            );
            tracking_line(&options, opts.media_tracking, out);
        }
        out.extend_from_slice(
            format!(
                "DIRECTION {},{}\r\nREFERENCE 0,0\r\n",
                options.direction, options.mirror
            )
            .as_bytes(),
        );
        write_adjustments(opts, out);
        out.extend_from_slice(
            format!(
                "SPEED {}\r\nDENSITY {}\r\n",
                speed_ips(
                    profile.ranges.speed_ips_x10.min,
                    profile.ranges.speed_ips_x10.max,
                    opts.speed_ips_x10
                ),
                profile
                    .ranges
                    .darkness
                    .to_native(opts.darkness_pct)
                    .clamp(0, 15)
            )
            .as_bytes(),
        );
        set_line(opts.label_mode, opts.cut_every, out);
        Ok(())
    }

    fn status_query(&self) -> Option<StatusQuery> {
        Some(StatusQuery {
            request: b"\x1B!?",
            reply: ReplyFraming::Fixed(1),
            timeout_ms: 500,
        })
    }

    fn parse_status(&self, reply: &[u8]) -> Result<StatusParse, Error> {
        status::parse_status(reply)
    }

    fn probe(&self) -> Option<ProbeQuery> {
        Some(ProbeQuery {
            request: b"~!T",
            reply: ReplyFraming::Terminator(b"\r"),
            timeout_ms: 500,
        })
    }

    fn parse_probe(&self, reply: &[u8]) -> Option<Identity> {
        status::parse_probe(reply)
    }

    fn confirmation(&self) -> Confirmation {
        // The status byte has no per-label counter. Odometer-based confirmation
        // (`~!@`) is a profile capability, but `Driver::confirmation` receives no
        // profile, so it cannot be selected here (contract follow-up).
        Confirmation::None
    }

    fn calibrate_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        // Gap calibration is the common case; `calibrate_tracking_commands` picks
        // BLINEDETECT for mark stock.
        self.calibrate_tracking_commands(MediaTracking::Gap, out)
    }

    fn calibrate_tracking_commands(
        &self,
        tracking: MediaTracking,
        out: &mut Vec<u8>,
    ) -> Option<()> {
        // With no arguments the printer feeds labels and measures the paper and the gap
        // (or black line) itself.
        match tracking {
            MediaTracking::Gap => out.extend_from_slice(b"GAPDETECT\r\n"),
            MediaTracking::Mark => out.extend_from_slice(b"BLINEDETECT\r\n"),
            MediaTracking::Continuous => return None,
        }
        Some(())
    }

    fn identify_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        out.extend_from_slice(b"SELFTEST\r\n");
        Some(())
    }

    fn validate_options(&self, options: &serde_json::Value) -> Vec<String> {
        let mut problems = Vec::new();
        if let Some(object) = options.as_object() {
            for key in object.keys() {
                if !KNOWN_DRIVER_OPTION_KEYS.contains(&key.as_str()) {
                    problems.push(format!("unknown tspl driver option {key}"));
                }
            }
        }
        if let Some(v) = options.get("codepage")
            && (v
                .as_str()
                .is_none_or(|s| s.bytes().any(|b| !(0x20..=0x7E).contains(&b) || b == b',')))
        {
            problems.push(format!(
                "codepage must be printable ASCII without commas, got {v}"
            ));
        }
        if let Some(v) = options.get("bitmap_polarity")
            && v.as_str().and_then(Polarity::from_option).is_none()
        {
            problems.push(format!(
                "bitmap_polarity must be \"zero-is-black\" or \"one-is-black\", got {v}"
            ));
        }
        for key in ["use_native_copies", "cls_per_page"] {
            if let Some(v) = options.get(key)
                && !v.is_boolean()
            {
                problems.push(format!("{key} must be a boolean, got {v}"));
            }
        }
        for key in ["direction", "mirror"] {
            if let Some(v) = options.get(key)
                && !matches!(v.as_u64(), Some(0 | 1))
            {
                problems.push(format!("{key} must be 0 or 1, got {v}"));
            }
        }
        for key in ["gap_mm", "mark_mm"] {
            if let Some(v) = options.get(key) {
                let ok = v.as_f64().is_some_and(|mm| (0.1..=25.4).contains(&mm));
                if !ok {
                    problems.push(format!("{key} must be within 0.1 and 25.4 mm, got {v}"));
                }
            }
        }
        problems
    }
}

/// `OFFSET` (tear/peel stop) and `SHIFT` (vertical image offset) lines, each clamped to
/// ±120 dots. Both are written on every page, zero included: a raw job may set them and
/// the printer keeps them, so the driver resets what it does not use.
fn write_adjustments(opts: &ResolvedOptions, out: &mut Vec<u8>) {
    let tear = um_to_dots(opts.tear_offset, opts.resolution.y)
        .clamp(-ADJUST_LIMIT_DOTS, ADJUST_LIMIT_DOTS);
    out.extend_from_slice(
        format!(
            "OFFSET {} mm\r\n",
            mm(signed_dots_to_tenths_mm(tear, opts.resolution.y))
        )
        .as_bytes(),
    );
    let top = um_to_dots(opts.media_top_offset, opts.resolution.y)
        .clamp(-ADJUST_LIMIT_DOTS, ADJUST_LIMIT_DOTS);
    out.extend_from_slice(format!("SHIFT {top}\r\n").as_bytes());
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use reyin_model::capabilities::IntRange;
    use reyin_model::testing::test_profile;

    use super::*;

    #[allow(clippy::unwrap_used)]
    fn resolved(profile: &DeviceProfile) -> ResolvedOptions {
        reyin_model::options::PrintOptions {
            media_size: Some(reyin_model::media::MediaSize {
                width: Um::from_mm(100),
                length: Some(Um::from_mm(150)),
            }),
            ..Default::default()
        }
        .resolve(&TsplDriver.capabilities(profile))
        .expect("default options resolve")
    }

    #[test]
    fn capabilities_are_clamped_to_tspl_limits() {
        let mut profile = test_profile();
        profile.media.max_width_dots = 40_000;
        profile.media.max_length = Um::from_mm(10_000);
        profile.ranges.speed_ips_x10 = IntRange {
            min: 0,
            max: 300,
            default: 40,
        };
        let caps = TsplDriver.capabilities(&profile);
        assert_eq!(caps.max_width, Dots(MAX_DOTS));
        // 8192 dots at 203 dpi ≈ 1026 mm.
        assert!(caps.max_length <= Um::from_mm(1027));
        assert_eq!(caps.speed_ips_x10.min, SPEED_MIN_X10);
        assert_eq!(caps.speed_ips_x10.max, SPEED_MAX_X10);
        assert!(caps.bidirectional);
    }

    #[test]
    fn offsets_are_clamped_to_the_adjustment_limit() {
        let mut profile = test_profile();
        profile.ranges.tear_offset_um = Some(IntRange {
            min: -3_000_000,
            max: 3_000_000,
            default: 10_000,
        });
        profile.ranges.media_offset_um = Some(IntRange {
            min: -3_000_000,
            max: 3_000_000,
            default: 0,
        });
        let caps = TsplDriver.capabilities(&profile);
        // ±120 dots at 203 dpi = ±15_014 um (integer truncation).
        assert_eq!(
            caps.tear_offset,
            Some(IntRange {
                min: -15_014,
                max: 15_014,
                default: 10_000,
            })
        );
        assert_eq!(
            caps.media_offset,
            Some(IntRange {
                min: -15_014,
                max: 15_014,
                default: 0,
            })
        );
    }

    #[test]
    fn continuous_capability_follows_the_profile() {
        let mut profile = test_profile();
        let caps = TsplDriver.capabilities(&profile);
        assert_eq!(
            caps.media_tracking,
            vec![MediaTracking::Gap, MediaTracking::Mark]
        );
        profile.features.insert(Features::CONTINUOUS);
        let caps = TsplDriver.capabilities(&profile);
        assert_eq!(
            caps.media_tracking,
            vec![
                MediaTracking::Gap,
                MediaTracking::Mark,
                MediaTracking::Continuous,
            ]
        );
    }

    #[test]
    fn mm_formatting_is_one_decimal_and_never_locale_dependent() {
        assert_eq!(mm(0), "0.0");
        assert_eq!(mm(20), "2.0");
        assert_eq!(mm(480), "48.0");
        assert_eq!(mm(-25), "-2.5");
        assert_eq!(mm(5), "0.5");
        assert_eq!(mm(-5), "-0.5");
    }

    #[test]
    fn dots_round_trip_through_tenths_mm_at_203_dpi() {
        // Every fixture dimension must convert to a one-decimal mm value that
        // the emulator (and the printer) converts back to the same dot count.
        for dots in [1u32, 2, 8, 37, 64, 96, 128, 200, 203, 384, 576, 799, 832] {
            let tenths = dots_to_tenths_mm(dots, 203);
            let back = ((tenths * 203 + 127) / 254) as u32;
            assert_eq!(back, dots, "{dots} dots -> {tenths} tenths -> {back}");
        }
    }

    #[test]
    fn high_dpi_falls_back_to_the_nearest_tenth() {
        // At 600 dpi 0.1 mm is 2.36 dots, so exact round-trips do not always
        // exist; the nearest value is used instead.
        let tenths = dots_to_tenths_mm(3, 600);
        assert!((0..=5).contains(&tenths));
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn settings_commands_match_the_spec() {
        let mut profile = test_profile();
        profile.driver = "tspl".into();
        profile.ranges.darkness = reyin_model::device::DarknessRange {
            min: 0,
            max: 100,
            default: 50,
            native_min: 0,
            native_max: 15,
        };
        let mut opts = resolved(&profile);
        opts.darkness_pct = 50;
        opts.tear_offset = Um::from_mm(1); // 8 dots at 203 dpi
        opts.media_top_offset = Um::from_mm(-1); // -8 dots
        let mut out = Vec::new();
        TsplDriver
            .settings_commands(&profile, &opts, &mut out)
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert_eq!(
            text,
            "SIZE 100.0 mm,150.0 mm\r\n\
             GAP 2.0 mm,0 mm\r\n\
             DIRECTION 0,0\r\n\
             REFERENCE 0,0\r\n\
             OFFSET 1.0 mm\r\n\
             SHIFT -8\r\n\
             SPEED 4\r\n\
             DENSITY 8\r\n\
             SET TEAR ON\r\n"
        );
    }

    #[test]
    fn settings_commands_follow_the_direction_options() {
        let mut profile = test_profile();
        profile.driver = "tspl".into();
        profile.driver_options = serde_json::json!({"direction": 1, "mirror": 1});
        let opts = resolved(&profile);
        let mut out = Vec::new();
        TsplDriver
            .settings_commands(&profile, &opts, &mut out)
            .expect("settings");
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("DIRECTION 1,1\r\n"), "{text}");
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn settings_for_continuous_stock_skip_size() {
        let mut profile = test_profile();
        profile.driver = "tspl".into();
        profile.features.insert(Features::CONTINUOUS);
        let opts = reyin_model::options::PrintOptions {
            media_size: Some(reyin_model::media::MediaSize {
                width: Um::from_mm(100),
                length: None,
            }),
            ..Default::default()
        }
        .resolve(&TsplDriver.capabilities(&profile))
        .expect("options resolve");
        let mut out = Vec::new();
        TsplDriver
            .settings_commands(&profile, &opts, &mut out)
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(!text.contains("SIZE"), "{text}");
        assert!(!text.contains("GAP"), "{text}");
        assert!(text.contains("SET TEAR ON"), "{text}");
    }

    /// GAPDETECT for gap stock, BLINEDETECT for mark stock, each only with its sensor
    /// (TSPL manual, `GAPDETECT` and `BLINEDETECT`).
    #[test]
    fn calibration_matches_the_stock_and_the_sensor() {
        use reyin_model::driver::calibration_commands;
        let mut profile = test_profile();
        profile.driver = "tspl".into();
        profile.features = Features::GAP_SENSOR | Features::MARK_SENSOR;
        let bytes = |profile: &DeviceProfile, tracking| {
            calibration_commands(&TsplDriver, profile, tracking)
        };
        assert_eq!(
            bytes(&profile, MediaTracking::Gap).as_deref(),
            Some(&b"GAPDETECT\r\n"[..])
        );
        assert_eq!(
            bytes(&profile, MediaTracking::Mark).as_deref(),
            Some(&b"BLINEDETECT\r\n"[..])
        );
        assert!(bytes(&profile, MediaTracking::Continuous).is_none());
        profile.features = Features::GAP_SENSOR;
        assert!(bytes(&profile, MediaTracking::Mark).is_none());
        profile.features = Features::empty();
        assert!(bytes(&profile, MediaTracking::Gap).is_none());
        // The profile-free call stays gap calibration.
        let mut out = Vec::new();
        assert!(TsplDriver.calibrate_commands(&mut out).is_some());
        assert_eq!(out, b"GAPDETECT\r\n");
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn settings_honour_tracking_and_label_mode_options() {
        let mut profile = test_profile();
        profile.driver = "tspl".into();
        profile
            .features
            .insert(Features::CUTTER | Features::MARK_SENSOR);
        profile.label_modes = vec![LabelMode::TearOff, LabelMode::Cutter];
        let opts = reyin_model::options::PrintOptions {
            media_size: Some(reyin_model::media::MediaSize {
                width: Um::from_mm(100),
                length: Some(Um::from_mm(150)),
            }),
            media_tracking: Some(MediaTracking::Mark),
            label_mode: Some(LabelMode::Cutter),
            cut_every: Some(2),
            ..Default::default()
        }
        .resolve(&TsplDriver.capabilities(&profile))
        .unwrap();
        let mut out = Vec::new();
        TsplDriver
            .settings_commands(&profile, &opts, &mut out)
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("BLINE 3.0 mm,0 mm\r\n"), "{text}");
        assert!(text.contains("SET CUTTER 2\r\n"), "{text}");
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn tracking_option_overrides_the_default_gap() {
        let mut profile = test_profile();
        profile.driver = "tspl".into();
        profile.driver_options = serde_json::json!({"gap_mm": 3.5, "mark_mm": 4});
        let opts = resolved(&profile);
        let mut out = Vec::new();
        TsplDriver
            .settings_commands(&profile, &opts, &mut out)
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("GAP 3.5 mm,0 mm\r\n"), "{text}");
    }

    #[test]
    fn validate_options_reports_bad_values() {
        let problems = TsplDriver.validate_options(&serde_json::json!({
            "bitmap_polarity": "black",
            "use_native_copies": "yes",
            "gap_mm": 0.05,
            "codepage": "UTF\n-8",
        }));
        assert_eq!(problems.len(), 4, "{problems:?}");
        assert!(
            TsplDriver
                .validate_options(&serde_json::json!({
                    "bitmap_polarity": "one-is-black",
                    "use_native_copies": true,
                    "cls_per_page": false,
                    "gap_mm": 2.0,
                }))
                .is_empty()
        );
    }

    #[test]
    fn validate_options_accepts_every_known_key() {
        let problems = TsplDriver.validate_options(&serde_json::json!({
            "codepage": "UTF-8",
            "bitmap_polarity": "zero-is-black",
            "use_native_copies": false,
            "cls_per_page": true,
            "gap_mm": 2.0,
            "mark_mm": 3.0,
        }));
        assert!(problems.is_empty(), "{problems:?}");
    }

    #[test]
    fn validate_options_reports_unknown_keys() {
        // Typos and other drivers' keys are reported, one message each.
        let problems = TsplDriver.validate_options(&serde_json::json!({
            "cls_per_page": true,
            "cls-per-page": true,
            "use_native_copiess": true,
        }));
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(
            problems.iter().any(|p| p.contains("cls-per-page")),
            "{problems:?}"
        );
        assert!(
            problems.iter().any(|p| p.contains("use_native_copiess")),
            "{problems:?}"
        );
        // A valid key mixed with an unknown one still validates the valid key.
        let problems = TsplDriver.validate_options(&serde_json::json!({
            "gap_mm": "wide",
            "darkness": 8,
        }));
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(
            problems.iter().any(|p| p.contains("gap_mm")),
            "{problems:?}"
        );
        assert!(
            problems.iter().any(|p| p.contains("darkness")),
            "{problems:?}"
        );
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn bad_driver_options_fail_new_job() {
        use reyin_model::ids::JobId;
        let mut profile = test_profile();
        profile.driver = "tspl".into();
        profile.driver_options = serde_json::json!({"bitmap_polarity": "inverted"});
        let opts = resolved(&profile);
        let setup = JobSetup {
            job: JobId::new(),
            options: opts,
            copies: 1,
            pages: None,
            title: "t".into(),
        };
        assert!(TsplDriver.new_job(&profile, &setup).is_err());
    }

    #[test]
    fn inverted_bitmap_quirk_selects_one_is_black() {
        let mut profile = test_profile();
        profile.driver = "tspl".into();
        profile.quirks.inverted_bitmap = true;
        let options = DriverOptions::parse(&profile.driver_options, &profile).unwrap();
        assert_eq!(options.polarity, Polarity::OneIsBlack);
        // An explicit driver option wins over the quirk.
        profile.driver_options = serde_json::json!({"bitmap_polarity": "zero-is-black"});
        let options = DriverOptions::parse(&profile.driver_options, &profile).unwrap();
        assert_eq!(options.polarity, Polarity::ZeroIsBlack);
    }

    #[test]
    fn identity_and_queries() {
        assert_eq!(TsplDriver.language(), Language::Tspl);
        assert_eq!(TsplDriver.confirmation(), Confirmation::None);
        let query = TsplDriver.status_query().unwrap();
        assert_eq!(query.request, b"\x1B!?");
        assert_eq!(query.reply, ReplyFraming::Fixed(1));
        assert_eq!(query.timeout_ms, 500);
        let probe = TsplDriver.probe().unwrap();
        assert_eq!(probe.request, b"~!T");
        assert_eq!(probe.reply, ReplyFraming::Terminator(b"\r"));
        let mut out = Vec::new();
        assert!(TsplDriver.calibrate_commands(&mut out).is_some());
        assert_eq!(out, b"GAPDETECT\r\n");
        out.clear();
        assert!(TsplDriver.identify_commands(&mut out).is_some());
        assert_eq!(out, b"SELFTEST\r\n");
        // No universal cancel command (see the crate spec).
        out.clear();
        assert!(TsplDriver.cancel_commands(&mut out).is_none());
        assert!(out.is_empty());
    }
}
