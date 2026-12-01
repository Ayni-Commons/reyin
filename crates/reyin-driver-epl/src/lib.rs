//! EPL2 driver for Reyin: encodes 1-bit rasters as `GW` direct graphic writes
//! inside `N … P` page programs for Eltron and Zebra desktop printers (LP/TLP
//! 2824, 2844, 3842 and early GK/GX in EPL mode) and parses `UQ` configuration
//! replies for identification. Pure code: no I/O.
//!
//! ```
//! use reyin_driver_epl::EplDriver;
//! use reyin_model::document::Language;
//! use reyin_model::driver::Driver;
//!
//! let driver = EplDriver;
//! assert_eq!(driver.id(), "epl");
//! assert_eq!(driver.language(), Language::Epl);
//! // EPL2 has no universal status query; recovery relies on transport errors
//! // and USB port status.
//! assert!(driver.status_query().is_none());
//! assert!(driver.probe().is_some());
//! ```
//!
//! Encoding one page (test profile, 203 dpi):
//!
//! ```
//! use reyin_driver_epl::EplDriver;
//! use reyin_model::driver::{Driver, JobEncoder};
//! use reyin_model::ids::JobId;
//! use reyin_model::media::MediaSize;
//! use reyin_model::options::PrintOptions;
//! use reyin_model::raster::{JobSetup, PageSetup, RasterBand};
//! use reyin_model::testing::test_profile;
//! use reyin_model::units::{Dots, Um};
//!
//! let driver = EplDriver;
//! let mut profile = test_profile();
//! profile.driver = "epl".into();
//! let options = PrintOptions {
//!     media_size: Some(MediaSize { width: Um::from_mm(48), length: Some(Um::from_mm(16)) }),
//!     ..Default::default()
//! }
//! .resolve(&driver.capabilities(&profile))
//! .expect("options resolve");
//! let setup = JobSetup { job: JobId::new(), options: options.clone(), copies: 2, pages: Some(1), title: "demo".into() };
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
//! assert!(text.starts_with("N\nq384\nQ128,16\n"), "{text}");
//! assert!(text.contains("GW0,0,48,128,"), "{text}");
//! assert!(text.ends_with("P2\n"), "{text}");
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
use reyin_model::options::{MediaTracking, ResolvedOptions};
use reyin_model::raster::JobSetup;
use reyin_model::units::{Dots, Um};
use reyin_model::{Error, ErrorCode};

use crate::job::Polarity;

/// Widest `q` / longest `Q` the reference emulator (`reyin-sim`) accepts, in dots.
pub(crate) const MAX_DOTS: u32 = 8192;
/// Slowest / fastest `S` speed code the EPL2 tables define, in tenths of an inch
/// per second (codes 1 through 6 mean 1.0–6.0 ips on the printers that support
/// them; see the speed-code table in the standard).
const SPEED_MIN_X10: i32 = 10;
const SPEED_MAX_X10: i32 = 60;
/// `Q` gap / black-line range at 203 dpi, in dots (16–240; 300 dpi models start at 18).
const TRACK_MIN_DOTS: i64 = 16;
const TRACK_MAX_DOTS: i64 = 240;
/// Gap height used for gap tracking unless the profile overrides it (`gap_mm`),
/// in tenths of a millimetre. Die-cut stock for this printer family is usually
/// 2–4 mm.
const DEFAULT_GAP_TENTHS_MM: i64 = 20;
/// Black-mark height used for mark tracking unless the profile overrides it
/// (`mark_mm`), in tenths of a millimetre.
const DEFAULT_MARK_TENTHS_MM: i64 = 30;
/// Largest accepted `gap_mm` / `mark_mm` option, in tenths of a millimetre.
const MAX_TRACKING_TENTHS_MM: i64 = 254;
/// Largest `Q` vertical offset (`Qp1,p2[±p3]`), in dots. The guide accepts only
/// positive offset values, so the tear-offset range is clamped to 0..=240 dots.
pub(crate) const OFFSET_LIMIT_DOTS: i64 = 240;
/// Horizontal image offset limit baked into `GW` x coordinates, in dots.
/// `GW` x is unsigned, so negative offsets are not representable.
pub(crate) const LEFT_LIMIT_DOTS: i64 = 240;
/// Every key `validate_options` understands; anything else in a profile's
/// `driver_options` is a typo or another driver's key and is reported rather
/// than silently dropped.
const KNOWN_DRIVER_OPTION_KEYS: [&str; 5] = [
    "bitmap_polarity",
    "line_mode",
    "epl_uq",
    "gap_mm",
    "mark_mm",
];

/// The EPL2 driver (`id() = "epl"`).
#[derive(Debug, Default, Copy, Clone)]
pub struct EplDriver;

/// Driver options parsed from the profile's `driver_options` JSON.
#[derive(Debug, Clone)]
pub(crate) struct DriverOptions {
    /// Bitmap polarity of the printer's `GW` command.
    polarity: Polarity,
    /// Emit `ESC EPL2` before every job to return a line-mode printer to page mode.
    line_mode: bool,
    /// Profile documents `UQ` support. Informational: `Driver::probe` receives no
    /// profile, so it cannot gate on this (see the crate spec).
    epl_uq: bool,
    /// `Q` gap height for gap tracking, in tenths of a millimetre.
    gap_tenths_mm: i64,
    /// `B` black-mark height for mark tracking, in tenths of a millimetre.
    mark_tenths_mm: i64,
}

impl Default for DriverOptions {
    fn default() -> Self {
        Self {
            polarity: Polarity::default(),
            line_mode: false,
            epl_uq: false,
            gap_tenths_mm: DEFAULT_GAP_TENTHS_MM,
            mark_tenths_mm: DEFAULT_MARK_TENTHS_MM,
        }
    }
}

impl DriverOptions {
    fn parse(value: &serde_json::Value) -> Result<Self, Error> {
        if !value.is_object() {
            return Err(Error::new(
                ErrorCode::EUnsupportedOption,
                "epl driver_options must be a JSON object",
            ));
        }
        let mut options = Self::default();
        if let Some(v) = value.get("bitmap_polarity") {
            let s = v.as_str().ok_or_else(|| {
                Error::new(
                    ErrorCode::EUnsupportedOption,
                    format!("epl bitmap_polarity must be a string, got {v}"),
                )
            })?;
            options.polarity = Polarity::from_option(s).ok_or_else(|| {
                Error::new(
                    ErrorCode::EUnsupportedOption,
                    format!("unknown epl bitmap_polarity option {v}"),
                )
            })?;
        }
        let bool_option = |key: &str, default: bool| -> Result<bool, Error> {
            match value.get(key) {
                None => Ok(default),
                Some(v) => v.as_bool().ok_or_else(|| {
                    Error::new(
                        ErrorCode::EUnsupportedOption,
                        format!("epl {key} must be a boolean, got {v}"),
                    )
                }),
            }
        };
        options.line_mode = bool_option("line_mode", false)?;
        options.epl_uq = bool_option("epl_uq", false)?;
        let tracking = |key: &str, default: i64| -> Result<i64, Error> {
            match value.get(key) {
                None => Ok(default),
                Some(v) => {
                    let mm = v.as_f64().ok_or_else(|| {
                        Error::new(
                            ErrorCode::EUnsupportedOption,
                            format!("epl {key} must be a number, got {v}"),
                        )
                    })?;
                    let tenths = (mm * 10.0).round();
                    if !(1.0..=MAX_TRACKING_TENTHS_MM as f64).contains(&tenths) {
                        return Err(Error::new(
                            ErrorCode::EUnsupportedOption,
                            format!("epl {key} must be within 0.1 and 25.4 mm, got {v}"),
                        ));
                    }
                    Ok(tenths as i64)
                }
            }
        };
        options.gap_tenths_mm = tracking("gap_mm", DEFAULT_GAP_TENTHS_MM)?;
        options.mark_tenths_mm = tracking("mark_mm", DEFAULT_MARK_TENTHS_MM)?;
        Ok(options)
    }
}

/// Micrometres to dots at `dpi`, rounded half away from zero. Unlike
/// [`reyin_model::units::Um::to_dots`], negative lengths stay negative
/// (offsets are signed before clamping).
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
/// 203 dpi every width in the tracking range has one; at 300+ dpi 0.1 mm spans
/// more than one dot, so the nearest value may be off by a dot on the printer).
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

/// The driver's view of a tracking dimension: dots for the `Q` command and
/// tenths of a millimetre for display.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Tracking {
    /// Dots sent in the `Q` command.
    pub(crate) dots: u32,
    /// The same dimension as a one-decimal millimetre value (display/tests).
    pub(crate) tenths_mm: i64,
}

impl Tracking {
    /// Convert a media gap/mark height to `Q` tracking dots, clamped to the
    /// guide's accepted range for the resolution.
    pub(crate) fn from_tenths_mm(tenths_mm: i64, dpi: u16) -> Self {
        let dots = um_to_dots(Um((tenths_mm * 100) as i32), dpi);
        let min = if i64::from(dpi) > 203 {
            18
        } else {
            TRACK_MIN_DOTS
        };
        let dots = dots.clamp(min, TRACK_MAX_DOTS) as u32;
        Self {
            dots,
            tenths_mm: dots_to_tenths_mm(dots, dpi),
        }
    }
}

/// Speed in whole ips for the `S` command, rounded and clamped to the profile
/// range and the EPL2 speed-code table (codes 1–6).
pub(crate) fn speed_code(speed_min_x10: i32, speed_max_x10: i32, speed_x10: u16) -> u32 {
    let min =
        (speed_min_x10.div_euclid(10) + i32::from(speed_min_x10.rem_euclid(10) != 0)).clamp(1, 6);
    let max = speed_max_x10.div_euclid(10).clamp(1, 6).max(min);
    ((i32::from(speed_x10) + 5) / 10).clamp(min, max) as u32
}

/// Clamp an offset range to `[0, limit_dots]` expressed in micrometres at
/// `dpi_y`, keeping min ≤ default ≤ max after the clamp.
fn clamped_offset_range(range: Option<IntRange>, limit_dots: i64, dpi_y: u16) -> Option<IntRange> {
    let limit_um = (limit_dots * 25_400 / i64::from(dpi_y.max(1))) as i32;
    range.map(|r| {
        let min = r.min.clamp(0, limit_um);
        let max = r.max.clamp(min, limit_um);
        IntRange {
            min,
            max,
            default: r.default.clamp(min, max),
        }
    })
}

/// Whether this driver may print values from an untrusted source (spec DRV-6, DRV-8).
///
/// `true` because the driver is raster-only: a value reaches the printer as pixels inside
/// the graphic block and never as a native text, barcode or field command, and the job
/// title is never written. The hostile-value corpus test in `tests/round_trip.rs`
/// (`hostile_corpus`) asserts this constant against the real encoder output; if that test
/// fails, set it to `false`. The emulator runs carry no firmware coverage.
pub const AUTOMATION_SAFE: bool = true;

impl Driver for EplDriver {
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
        "epl"
    }

    fn language(&self) -> Language {
        Language::Epl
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
            .filter(|&d| d > 0)
            .max()
            .unwrap_or(203);
        // Page length is bounded by the same emulator-page limit as the width
        // (8192 dots, the TSPL precedent): `begin_page` rejects longer pages,
        // so advertising the protocol's 65535-dot `Q` range would only let
        // options resolve that the encoder cannot carry.
        let max_length_um = i64::from(MAX_DOTS) * 25_400 / i64::from(dpi_y);
        // EPL2 has no universal status query; never advertise one even if the
        // profile claims it (recovery relies on transport errors and USB port
        // status, per the crate spec).
        let mut features = profile.features;
        features.remove(Features::STATUS_QUERY);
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
                vec![reyin_model::options::LabelMode::TearOff]
            } else {
                profile.label_modes.clone()
            },
            media_tracking,
            print_methods: if profile.print_methods.is_empty() {
                vec![reyin_model::options::PrintMethod::DirectThermal]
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
            // `Q{len},{gap}[+p3]`: positive-only vertical offset, 0..=240 dots.
            tear_offset: clamped_offset_range(
                profile.ranges.tear_offset_um,
                OFFSET_LIMIT_DOTS,
                dpi_y,
            ),
            // `GW` x is unsigned: positive-only horizontal offset, 0..=240 dots.
            media_offset: clamped_offset_range(
                profile.ranges.media_offset_um,
                LEFT_LIMIT_DOTS,
                dpi_y,
            ),
            rolls: profile.rolls.clone(),
            features,
            bidirectional: true,
        }
    }

    fn new_job(
        &self,
        profile: &DeviceProfile,
        setup: &JobSetup,
    ) -> Result<Box<dyn JobEncoder>, Error> {
        let options = DriverOptions::parse(&profile.driver_options)?;
        Ok(Box::new(
            job::EplJobEncoder::new(
                options,
                setup,
                profile.ranges.darkness,
                profile.ranges.speed_ips_x10.min,
                profile.ranges.speed_ips_x10.max,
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
        let options = DriverOptions::parse(&profile.driver_options)?;
        // EPL2 applies settings as they are sent; there is no separate save
        // command. Continuous stock has no fixed length; the job header sends
        // `Q` per page.
        let length_known = opts.media_size.length.is_some();
        if length_known && opts.media_tracking != MediaTracking::Continuous {
            let width = um_to_dots(opts.media_size.width, opts.resolution.x)
                .clamp(1, i64::from(MAX_DOTS)) as u32;
            let length = um_to_dots(
                opts.media_size.length.unwrap_or_default(),
                opts.resolution.y,
            )
            .clamp(1, i64::from(MAX_DOTS)) as u32;
            out.extend_from_slice(format!("q{width}\n").as_bytes());
            out.extend_from_slice(
                job::form_length_line(
                    length,
                    opts.media_tracking,
                    &options,
                    opts.resolution.y,
                    opts.tear_offset,
                )
                .as_bytes(),
            );
        }
        out.extend_from_slice(
            format!(
                "S{}\nD{}\nZT\n",
                speed_code(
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
        if let Some(line) = job::options_line(opts)? {
            out.extend_from_slice(line.as_bytes());
        }
        Ok(())
    }

    fn status_query(&self) -> Option<StatusQuery> {
        None
    }

    fn parse_status(&self, _reply: &[u8]) -> Result<StatusParse, Error> {
        Err(Error::new(
            ErrorCode::EUnsupportedOption,
            "EPL2 has no universal status query (recovery uses transport errors and USB port status)",
        ))
    }

    fn probe(&self) -> Option<ProbeQuery> {
        // `Driver::probe` receives no profile, so the `epl_uq` driver option
        // cannot gate this; `UQ` is read-only and printers without it ignore
        // the command, so discovery falls back to USB-ID matching (see the
        // crate spec). The reply is the configuration printout, terminated by
        // a blank line (`\n\n` also matches a CRLF blank line). The request
        // carries the LF terminator: EPL2 line parsers execute on LF, so a
        // bare `UQ` would sit in the printer's buffer unexecuted.
        Some(ProbeQuery {
            request: b"UQ\n",
            reply: ReplyFraming::Terminator(b"\n\n"),
            timeout_ms: 1000,
        })
    }

    fn parse_probe(&self, reply: &[u8]) -> Option<Identity> {
        status::parse_uq(reply)
    }

    fn confirmation(&self) -> Confirmation {
        Confirmation::None
    }

    fn calibrate_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        out.extend_from_slice(b"xa\n");
        Some(())
    }

    fn identify_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        // `U` prints the configuration label (the same printout `UQ` returns
        // line by line).
        out.extend_from_slice(b"U\n");
        Some(())
    }

    fn validate_options(&self, options: &serde_json::Value) -> Vec<String> {
        let mut problems = Vec::new();
        if let Some(object) = options.as_object() {
            for key in object.keys() {
                if !KNOWN_DRIVER_OPTION_KEYS.contains(&key.as_str()) {
                    problems.push(format!("unknown epl driver option {key}"));
                }
            }
        }
        if let Some(v) = options.get("bitmap_polarity")
            && v.as_str().and_then(Polarity::from_option).is_none()
        {
            problems.push(format!(
                "bitmap_polarity must be \"zero-is-black\" or \"one-is-black\", got {v}"
            ));
        }
        for key in ["line_mode", "epl_uq"] {
            if let Some(v) = options.get(key)
                && !v.is_boolean()
            {
                problems.push(format!("{key} must be a boolean, got {v}"));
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

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use reyin_model::capabilities::IntRange;
    use reyin_model::device::DarknessRange;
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
        .resolve(&EplDriver.capabilities(profile))
        .expect("default options resolve")
    }

    fn epl_profile(driver_options: serde_json::Value) -> DeviceProfile {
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
    fn capabilities_are_clamped_to_epl_limits() {
        let mut profile = epl_profile(serde_json::json!({}));
        profile.media.max_width_dots = 40_000;
        profile.media.max_length = Um::from_mm(10_000);
        profile.ranges.speed_ips_x10 = IntRange {
            min: 0,
            max: 300,
            default: 40,
        };
        let caps = EplDriver.capabilities(&profile);
        assert_eq!(caps.max_width, Dots(MAX_DOTS));
        // 8192 dots at 203 dpi ≈ 1026 mm, the emulator-page limit (TSPL precedent).
        assert!(caps.max_length <= Um::from_mm(1026));
        assert_eq!(caps.speed_ips_x10.min, SPEED_MIN_X10);
        assert_eq!(caps.speed_ips_x10.max, SPEED_MAX_X10);
        assert!(caps.bidirectional);
    }

    #[test]
    fn capabilities_never_advertise_status_query() {
        let profile = epl_profile(serde_json::json!({}));
        assert!(profile.features.contains(Features::STATUS_QUERY));
        let caps = EplDriver.capabilities(&profile);
        assert!(!caps.features.contains(Features::STATUS_QUERY));
        // Other feature flags pass through unchanged.
        assert!(caps.features.contains(Features::GAP_SENSOR));
    }

    #[test]
    fn continuous_capability_follows_the_profile() {
        let mut profile = epl_profile(serde_json::json!({}));
        let caps = EplDriver.capabilities(&profile);
        assert_eq!(
            caps.media_tracking,
            vec![MediaTracking::Gap, MediaTracking::Mark]
        );

        profile.features.insert(Features::CONTINUOUS);
        let caps = EplDriver.capabilities(&profile);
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
    fn offsets_are_clamped_positive() {
        let mut profile = epl_profile(serde_json::json!({}));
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
        let caps = EplDriver.capabilities(&profile);
        let tear = caps.tear_offset.unwrap();
        assert!(tear.min >= 0, "{tear:?}");
        assert!(
            tear.min <= tear.default && tear.default <= tear.max,
            "{tear:?}"
        );
        let left = caps.media_offset.unwrap();
        assert!(left.min >= 0, "{left:?}");
    }

    #[test]
    fn speed_codes_round_to_whole_ips_within_profile_range() {
        // LP 2844 table: 2 = 2.0, 3 = 3.0, 4 = 4.0 ips.
        assert_eq!(speed_code(20, 40, 20), 2);
        assert_eq!(speed_code(20, 40, 25), 3);
        assert_eq!(speed_code(20, 40, 35), 4);
        assert_eq!(speed_code(20, 40, 40), 4);
        assert_eq!(speed_code(20, 40, 5), 2, "clamped to the profile minimum");
        assert_eq!(
            speed_code(0, 300, 55),
            6,
            "clamped to the EPL2 table maximum"
        );
        assert_eq!(speed_code(0, 300, 50), 5, "5.0 ips rounds down to code 5");
    }

    #[test]
    fn tracking_dots_round_trip_through_tenths_mm_at_203_dpi() {
        for dots in [16u32, 18, 24, 32, 64, 96, 128, 240] {
            let tenths = dots_to_tenths_mm(dots, 203);
            let t = Tracking::from_tenths_mm(tenths, 203);
            assert_eq!(t.dots, dots, "{dots} dots");
            assert_eq!(t.tenths_mm, tenths, "{dots} dots");
        }
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn settings_commands_match_the_spec() {
        let profile = epl_profile(serde_json::json!({}));
        let mut opts = resolved(&profile);
        opts.darkness_pct = 50;
        let mut out = Vec::new();
        EplDriver
            .settings_commands(&profile, &opts, &mut out)
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert_eq!(text, "q799\nQ1199,16\nS4\nD8\nZT\nOD\n");
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn settings_for_continuous_stock_skip_form_length() {
        let mut profile = epl_profile(serde_json::json!({}));
        profile.features.insert(Features::CONTINUOUS);
        let opts = reyin_model::options::PrintOptions {
            media_size: Some(reyin_model::media::MediaSize {
                width: Um::from_mm(100),
                length: None,
            }),
            media_tracking: Some(MediaTracking::Continuous),
            ..Default::default()
        }
        .resolve(&EplDriver.capabilities(&profile))
        .expect("options resolve");
        let mut out = Vec::new();
        EplDriver
            .settings_commands(&profile, &opts, &mut out)
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(!text.contains('q'), "{text}");
        assert!(!text.contains('Q'), "{text}");
        assert!(text.starts_with("S4\nD8\nZT\n"), "{text}");
    }

    #[test]
    fn validate_options_reports_bad_values() {
        let problems = EplDriver.validate_options(&serde_json::json!({
            "bitmap_polarity": "black",
            "line_mode": "yes",
            "gap_mm": 0.05,
        }));
        assert_eq!(problems.len(), 3, "{problems:?}");
        let problems = EplDriver.validate_options(&serde_json::json!({
            "use_native_copies": true,
        }));
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            EplDriver
                .validate_options(&serde_json::json!({
                    "bitmap_polarity": "one-is-black",
                    "line_mode": true,
                    "epl_uq": true,
                    "gap_mm": 2.0,
                    "mark_mm": 3.0,
                }))
                .is_empty()
        );
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn bad_driver_options_fail_new_job() {
        use reyin_model::ids::JobId;
        let profile = epl_profile(serde_json::json!({"bitmap_polarity": "inverted"}));
        let opts = resolved(&profile);
        let setup = JobSetup {
            job: JobId::new(),
            options: opts,
            copies: 1,
            pages: None,
            title: "t".into(),
        };
        assert!(EplDriver.new_job(&profile, &setup).is_err());
    }

    #[test]
    fn capabilities_survive_all_zero_resolutions() {
        // Profiles with only zero resolutions must not divide by zero; the
        // length limit falls back to the default 203 dpi (the DYMO form).
        let mut profile = epl_profile(serde_json::json!({}));
        profile.media.resolutions = vec![reyin_model::units::Dpi { x: 0, y: 0 }];
        let caps = EplDriver.capabilities(&profile);
        assert_eq!(caps.resolutions.len(), 1);
        assert!(caps.max_length > Um(0));

        // A zero entry next to a real one is skipped, not maxed.
        profile.media.resolutions = vec![
            reyin_model::units::Dpi { x: 0, y: 0 },
            reyin_model::units::Dpi::square(300),
        ];
        let caps = EplDriver.capabilities(&profile);
        // 8192 dots at 300 dpi ≈ 694 mm.
        assert!(caps.max_length <= Um::from_mm(694), "{:?}", caps.max_length);
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn non_boolean_line_mode_and_epl_uq_fail_new_job() {
        use reyin_model::ids::JobId;
        for options in [
            serde_json::json!({"line_mode": "yes"}),
            serde_json::json!({"epl_uq": 1}),
        ] {
            let profile = epl_profile(options);
            let opts = resolved(&profile);
            let setup = JobSetup {
                job: JobId::new(),
                options: opts,
                copies: 1,
                pages: None,
                title: "t".into(),
            };
            let error = EplDriver
                .new_job(&profile, &setup)
                .err()
                .expect("job must be rejected");
            assert_eq!(error.code, ErrorCode::EUnsupportedOption);
        }
    }

    #[test]
    fn identity_and_queries() {
        assert_eq!(EplDriver.language(), Language::Epl);
        assert_eq!(EplDriver.confirmation(), Confirmation::None);
        assert!(EplDriver.status_query().is_none());
        let probe = EplDriver.probe().unwrap();
        assert_eq!(probe.request, b"UQ\n");
        assert_eq!(probe.reply, ReplyFraming::Terminator(b"\n\n"));
        let mut out = Vec::new();
        assert!(EplDriver.calibrate_commands(&mut out).is_some());
        assert_eq!(out, b"xa\n");
        out.clear();
        assert!(EplDriver.identify_commands(&mut out).is_some());
        assert_eq!(out, b"U\n");
        // No EPL2 cancel command: `^@` resets the printer, which is too destructive.
        out.clear();
        assert!(EplDriver.cancel_commands(&mut out).is_none());
        assert!(out.is_empty());
        // `parse_status` is a programming error without a status query.
        assert!(EplDriver.parse_status(b"anything").is_err());
    }
}
