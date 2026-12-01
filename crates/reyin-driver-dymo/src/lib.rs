//! DYMO LabelWriter driver for Reyin: encodes 1-bit rasters as `SYN` / `ETB`
//! raster lines under `ESC B`/`ESC D`/`ESC L` page headers for LabelWriter 4xx
//! printers (400, 450, 450 Turbo, 450 Twin Turbo, 4XL) and parses the one-byte
//! `ESC A` status reply. Pure code: no I/O.
//!
//! ```
//! use reyin_driver_dymo::DymoDriver;
//! use reyin_model::driver::Driver;
//!
//! let driver = DymoDriver;
//! assert_eq!(driver.id(), "dymo");
//! assert!(driver.status_query().is_some());
//! assert!(driver.probe().is_none());
//! assert!(driver.calibrate_commands(&mut Vec::new()).is_none());
//! ```
//!
//! Encoding one page (test profile shaped like a LabelWriter 450):
//!
//! ```
//! use reyin_driver_dymo::DymoDriver;
//! use reyin_model::driver::{Driver, JobEncoder};
//! use reyin_model::ids::JobId;
//! use reyin_model::media::MediaSize;
//! use reyin_model::options::PrintOptions;
//! use reyin_model::raster::{JobSetup, PageSetup, RasterBand};
//! use reyin_model::units::{Dots, Um};
//!
//! let driver = DymoDriver;
//! let mut profile = reyin_model::testing::test_profile();
//! profile.driver = "dymo".into();
//! profile.driver_options = serde_json::json!({"generation": "lw4"});
//! profile.media.resolutions = vec![reyin_model::units::Dpi::square(300)];
//! profile.media.max_width_dots = 672;
//! let options = PrintOptions {
//!     media_size: Some(MediaSize { width: Um::from_mm(28), length: Some(Um::from_mm(89)) }),
//!     ..Default::default()
//! }
//! .resolve(&driver.capabilities(&profile))
//! .expect("options resolve");
//! let setup = JobSetup { job: JobId::new(), options: options.clone(), copies: 1, pages: Some(1), title: "demo".into() };
//! let mut encoder = driver.new_job(&profile, &setup).expect("job");
//! let page = PageSetup { index: 0, width: Dots(331), length: Dots(1051), dpi: options.resolution, options, last: true };
//! let row = [0xFFu8; 42];
//! let band = RasterBand { y: 0, rows: 1, width: 331, stride: 42, data: &row };
//! let mut out = Vec::new();
//! encoder.begin_job(&mut out).unwrap();
//! encoder.begin_page(&page, &mut out).unwrap();
//! encoder.band(&band, &mut out).unwrap();
//! encoder.end_page(&page, &mut out).unwrap();
//! encoder.end_job(&mut out).unwrap();
//! assert_eq!(&out[..2], &[0x1B, 0x40]); // ESC @ reset
//! assert!(out.windows(4).any(|w| w == [0x1B, 0x44, 42, 0x1B])); // ESC D 42
//! assert!(out.ends_with(&[0x1B, 0x45])); // ESC E form feed
//! ```
#![forbid(unsafe_code)]

mod job;
mod raw;
mod status;

use reyin_model::capabilities::{Capabilities, Features, IntRange};
use reyin_model::device::DeviceProfile;
use reyin_model::document::Language;
use reyin_model::driver::{
    Confirmation, Driver, Identity, JobEncoder, ProbeQuery, ReplyFraming, StatusParse, StatusQuery,
};
use reyin_model::options::{MediaTracking, PrintMethod, ResolvedOptions};
use reyin_model::raster::JobSetup;
use reyin_model::units::{Dots, Um};
use reyin_model::{Error, ErrorCode};

/// Widest `ESC D` line the protocol can express, in bytes (156 × 8 = 1248 dots,
/// the LabelWriter 4XL head; 672-dot heads use at most 84, which the profile
/// narrows further).
pub const MAX_BYTES_PER_ROW: u32 = 156;
/// Longest `ESC L` label length, in dots (the field is a big-endian u16).
pub const MAX_LABEL_LENGTH_DOTS: u32 = 65_535;
/// Largest `ESC B` dot tab, in bytes (the field is one byte).
pub const MAX_DOT_TAB_BYTES: u32 = 255;

/// Every key `validate_options` understands; anything else in a profile's
/// `driver_options` is a typo or another driver's key and is reported rather
/// than silently dropped.
const KNOWN_DRIVER_OPTION_KEYS: [&str; 1] = ["generation"];

/// The DYMO LabelWriter driver (`id() = "dymo"`).
///
/// Implemented protocol generation: `lw4` (LabelWriter 4xx). The `lw5`
/// generation (LabelWriter 5xx) is rejected with a clear error until the
/// LW 550 technical reference is available (see the standard in
/// `docs/standards/dymo-labelwriter.md`).
#[derive(Debug, Default, Copy, Clone)]
pub struct DymoDriver;

/// Protocol generation from the profile's `driver_options`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
enum Generation {
    /// LabelWriter 4xx command set.
    #[default]
    Lw4,
    /// LabelWriter 5xx command set (not implemented).
    Lw5,
}

impl Generation {
    fn from_option(value: &str) -> Option<Self> {
        match value {
            "lw4" => Some(Self::Lw4),
            "lw5" => Some(Self::Lw5),
            _ => None,
        }
    }
}

/// Driver options parsed from the profile's `driver_options` JSON.
#[derive(Debug, Clone, Default)]
struct DriverOptions {
    generation: Generation,
}

impl DriverOptions {
    fn parse(value: &serde_json::Value) -> Result<Self, Error> {
        if !value.is_object() {
            return Err(Error::new(
                ErrorCode::EUnsupportedOption,
                "dymo driver_options must be a JSON object",
            ));
        }
        let generation = match value.get("generation") {
            None => Generation::default(),
            Some(v) => {
                let s = v.as_str().ok_or_else(|| {
                    Error::new(
                        ErrorCode::EUnsupportedOption,
                        format!("dymo generation must be a string, got {v}"),
                    )
                })?;
                Generation::from_option(s).ok_or_else(|| {
                    Error::new(
                        ErrorCode::EUnsupportedOption,
                        format!("unknown dymo generation option {v}"),
                    )
                })?
            }
        };
        Ok(Self { generation })
    }
}

/// Micrometres to dots at `dpi`, rounded half away from zero. Negative
/// offsets are not representable in the lw4 command set and clamp at 0.
fn um_to_dots(um: Um, dpi: u16) -> i64 {
    let n = i64::from(um.0) * i64::from(dpi);
    if n >= 0 { (n + 12_700) / 25_400 } else { 0 }
}

/// Whether this driver may print values from an untrusted source (spec DRV-6, DRV-8).
///
/// `true` because the driver is raster-only: a value reaches the printer as pixels inside
/// the graphic block and never as a native text, barcode or field command, and the job
/// title is never written. The hostile-value corpus test in `tests/round_trip.rs`
/// (`hostile_corpus`) asserts this constant against the real encoder output; if that test
/// fails, set it to `false`. The emulator runs carry no firmware coverage.
pub const AUTOMATION_SAFE: bool = true;

impl Driver for DymoDriver {
    fn automation_safe(&self) -> bool {
        AUTOMATION_SAFE
    }

    fn id(&self) -> &'static str {
        "dymo"
    }

    fn raw_filter(
        &self,
        profile: &reyin_model::device::DeviceProfile,
    ) -> Option<reyin_model::driver::RawFilter> {
        Some(raw::filter_for_width(profile.media.max_width_dots))
    }

    fn language(&self) -> Language {
        Language::DymoLw
    }

    fn capabilities(&self, profile: &DeviceProfile) -> Capabilities {
        // Zero-dpi entries are ignored for the dot math: a profile that lists
        // one is malformed, and dividing by it would panic.
        let dpi_x = profile
            .media
            .resolutions
            .iter()
            .map(|d| d.x)
            .filter(|&d| d > 0)
            .max()
            .unwrap_or(300);
        let dpi_y = profile
            .media
            .resolutions
            .iter()
            .map(|d| d.y)
            .filter(|&d| d > 0)
            .max()
            .unwrap_or(300);
        let max_length_um = i64::from(MAX_LABEL_LENGTH_DOTS) * 25_400 / i64::from(dpi_y);
        let dot_tab_limit_um =
            (i64::from(MAX_DOT_TAB_BYTES) * 8 * 25_400 / i64::from(dpi_x)) as i32;
        let mut media_tracking = vec![MediaTracking::Gap];
        if profile.features.contains(Features::CONTINUOUS) {
            media_tracking.push(MediaTracking::Continuous);
        }
        Capabilities {
            resolutions: profile.media.resolutions.clone(),
            max_width: Dots(profile.media.max_width_dots.min(MAX_BYTES_PER_ROW * 8)),
            min_length: profile.media.min_length,
            max_length: Um(profile.media.max_length.0.min(max_length_um as i32)),
            label_modes: if profile.label_modes.is_empty() {
                vec![reyin_model::options::LabelMode::TearOff]
            } else {
                profile.label_modes.clone()
            },
            media_tracking,
            // LabelWriters are direct thermal and have no mark sensor.
            print_methods: vec![PrintMethod::DirectThermal],
            darkness_pct: IntRange {
                min: profile.ranges.darkness.min,
                max: profile.ranges.darkness.max,
                default: profile.ranges.darkness.default,
            },
            // No speed control in the lw4 command set.
            speed_ips_x10: IntRange {
                min: 0,
                max: 0,
                default: 0,
            },
            tear_offset: None,
            media_offset: profile.ranges.media_offset_um.map(|range| IntRange {
                min: range.min.clamp(-dot_tab_limit_um, dot_tab_limit_um),
                max: range.max.clamp(-dot_tab_limit_um, dot_tab_limit_um),
                default: range.default.clamp(-dot_tab_limit_um, dot_tab_limit_um),
            }),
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
        let options = DriverOptions::parse(&profile.driver_options)?;
        if options.generation == Generation::Lw5 {
            return Err(Error::new(
                ErrorCode::EUnsupportedOption,
                "dymo generation \"lw5\" (LabelWriter 5xx) is not implemented: the LW 550 \
                 technical reference is required and the command set is intentionally \
                 unspecified (docs/standards/dymo-labelwriter.md)",
            ));
        }
        let _ = setup;
        Ok(Box::new(
            job::DymoJobEncoder::new(
                profile.media.max_width_dots.min(MAX_BYTES_PER_ROW * 8),
                profile.media.max_length,
            )
            .with_raw_filter(self.raw_filter(profile)),
        ))
    }

    fn settings_commands(
        &self,
        profile: &DeviceProfile,
        _opts: &ResolvedOptions,
        _out: &mut Vec<u8>,
    ) -> Result<(), Error> {
        // The lw4 command set has no persistent settings store: print mode,
        // density, dot tab and length are all per job (see the job encoder).
        DriverOptions::parse(&profile.driver_options)?;
        Ok(())
    }

    fn status_query(&self) -> Option<StatusQuery> {
        Some(StatusQuery {
            request: b"\x1B\x41",
            reply: ReplyFraming::Fixed(1),
            timeout_ms: 500,
        })
    }

    fn parse_status(&self, reply: &[u8]) -> Result<StatusParse, Error> {
        status::parse_status(reply)
    }

    fn probe(&self) -> Option<ProbeQuery> {
        // lw4 has no identification command; discovery relies on the USB
        // VID 0x0922 and the PID table in the device profiles.
        None
    }

    fn parse_probe(&self, _reply: &[u8]) -> Option<Identity> {
        None
    }

    fn confirmation(&self) -> Confirmation {
        // The one-byte status has no per-label counter.
        Confirmation::None
    }

    fn validate_options(&self, options: &serde_json::Value) -> Vec<String> {
        let mut problems = Vec::new();
        if let Some(object) = options.as_object() {
            for key in object.keys() {
                if !KNOWN_DRIVER_OPTION_KEYS.contains(&key.as_str()) {
                    problems.push(format!("unknown dymo driver option {key}"));
                }
            }
        }
        match options.get("generation") {
            None => {}
            Some(v) => match v.as_str().and_then(Generation::from_option) {
                Some(Generation::Lw4) => {}
                Some(Generation::Lw5) => problems.push(
                    "generation \"lw5\" (LabelWriter 5xx) is not implemented yet; \
                     use \"lw4\" or a 4xx profile"
                        .into(),
                ),
                None => problems.push(format!("generation must be \"lw4\" or \"lw5\", got {v}")),
            },
        }
        problems
    }

    fn calibrate_commands(&self, _out: &mut Vec<u8>) -> Option<()> {
        // No sensor-calibration command in the lw4 command set.
        None
    }

    fn identify_commands(&self, _out: &mut Vec<u8>) -> Option<()> {
        // lw4 is raster-only (no text or self-test command); nothing safe to emit
        // without a page context.
        None
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use reyin_model::capabilities::IntRange;
    use reyin_model::options::{PrintOptions, Roll};
    use reyin_model::testing::test_profile;

    use super::*;

    /// A test profile shaped like a LabelWriter 450 (300 dpi, 672-dot head).
    fn lw450_profile(driver_options: serde_json::Value) -> DeviceProfile {
        let mut profile = test_profile();
        profile.driver = "dymo".into();
        profile.driver_options = driver_options;
        profile.media.resolutions = vec![reyin_model::units::Dpi::square(300)];
        profile.media.max_width_dots = 672;
        profile.media.max_length = Um::from_mm(990);
        profile.ranges.darkness = reyin_model::device::DarknessRange {
            min: 0,
            max: 100,
            default: 50,
            native_min: 0,
            native_max: 3,
        };
        profile.ranges.speed_ips_x10 = IntRange {
            min: 0,
            max: 0,
            default: 0,
        };
        profile
    }

    #[allow(clippy::unwrap_used)]
    fn resolved(profile: &DeviceProfile) -> ResolvedOptions {
        PrintOptions {
            media_size: Some(reyin_model::media::MediaSize {
                width: Um::from_mm(28),
                length: Some(Um::from_mm(89)),
            }),
            ..Default::default()
        }
        .resolve(&DymoDriver.capabilities(profile))
        .expect("default options resolve")
    }

    #[test]
    fn capabilities_tolerate_zero_dpi_profiles() {
        use reyin_model::units::Dpi;
        let mut profile = lw450_profile(serde_json::json!({}));
        profile.media.resolutions = vec![Dpi { x: 0, y: 0 }];
        profile.media.max_length = Um::from_mm(10_000);
        // Must not panic on the zero dpi; the dot math falls back to 300.
        let caps = DymoDriver.capabilities(&profile);
        assert_eq!(
            caps.max_length,
            Um((u64::from(MAX_LABEL_LENGTH_DOTS) * 25_400 / 300) as i32)
        );

        // A zero entry next to a real one is ignored, not maxed to zero.
        profile.media.resolutions = vec![Dpi { x: 0, y: 0 }, Dpi { x: 300, y: 600 }];
        let caps = DymoDriver.capabilities(&profile);
        assert_eq!(
            caps.max_length,
            Um((u64::from(MAX_LABEL_LENGTH_DOTS) * 25_400 / 600) as i32)
        );
    }

    #[test]
    fn capabilities_are_clamped_to_lw4_limits() {
        let mut profile = lw450_profile(serde_json::json!({}));
        profile.media.max_width_dots = 40_000;
        profile.media.max_length = Um::from_mm(10_000);
        let caps = DymoDriver.capabilities(&profile);
        assert_eq!(caps.max_width, Dots(MAX_BYTES_PER_ROW * 8));
        // 65535 dots at 300 dpi ≈ 5552 mm.
        assert!(caps.max_length <= Um::from_mm(5553));
        assert_eq!(
            caps.speed_ips_x10,
            IntRange {
                min: 0,
                max: 0,
                default: 0
            }
        );
        assert_eq!(caps.tear_offset, None);
        assert_eq!(caps.print_methods, vec![PrintMethod::DirectThermal]);
        assert!(caps.bidirectional);
    }

    #[test]
    fn media_tracking_is_narrowed_and_continuous_follows_the_profile() {
        let mut profile = lw450_profile(serde_json::json!({}));
        let caps = DymoDriver.capabilities(&profile);
        assert_eq!(caps.media_tracking, vec![MediaTracking::Gap]);
        profile.features.insert(Features::CONTINUOUS);
        let caps = DymoDriver.capabilities(&profile);
        assert_eq!(
            caps.media_tracking,
            vec![MediaTracking::Gap, MediaTracking::Continuous]
        );
    }

    #[test]
    fn media_offset_is_clamped_to_the_dot_tab_limit() {
        let mut profile = lw450_profile(serde_json::json!({}));
        profile.ranges.media_offset_um = Some(IntRange {
            min: -3_000_000,
            max: 3_000_000,
            default: 0,
        });
        let caps = DymoDriver.capabilities(&profile);
        // ±255 bytes = ±2040 dots at 300 dpi = ±172_720 um.
        assert_eq!(
            caps.media_offset,
            Some(IntRange {
                min: -172_720,
                max: 172_720,
                default: 0,
            })
        );
    }

    #[test]
    fn rolls_pass_through_for_twin_turbo_profiles() {
        let mut profile = lw450_profile(serde_json::json!({}));
        profile.rolls = vec![Roll::Main, Roll::Index(0), Roll::Index(1), Roll::Auto];
        let caps = DymoDriver.capabilities(&profile);
        assert_eq!(
            caps.rolls,
            vec![Roll::Main, Roll::Index(0), Roll::Index(1), Roll::Auto]
        );
    }

    #[test]
    fn settings_commands_emit_nothing() {
        let profile = lw450_profile(serde_json::json!({}));
        let opts = resolved(&profile);
        let mut out = Vec::new();
        DymoDriver
            .settings_commands(&profile, &opts, &mut out)
            .unwrap();
        assert!(out.is_empty());
    }

    #[test]
    fn identity_and_queries() {
        assert_eq!(DymoDriver.language(), Language::DymoLw);
        assert_eq!(DymoDriver.confirmation(), Confirmation::None);
        let query = DymoDriver.status_query().unwrap();
        assert_eq!(query.request, b"\x1B\x41");
        assert_eq!(query.reply, ReplyFraming::Fixed(1));
        assert_eq!(query.timeout_ms, 500);
        assert!(DymoDriver.probe().is_none());
        assert!(DymoDriver.parse_probe(b"\x00").is_none());
        let mut out = Vec::new();
        assert!(DymoDriver.calibrate_commands(&mut out).is_none());
        assert!(DymoDriver.identify_commands(&mut out).is_none());
        assert!(DymoDriver.cancel_commands(&mut out).is_none());
        assert!(out.is_empty());
    }

    #[test]
    fn validate_options_reports_bad_values() {
        let problems = DymoDriver.validate_options(&serde_json::json!({
            "generation": "lw6",
        }));
        assert_eq!(problems.len(), 1, "{problems:?}");
        let problems = DymoDriver.validate_options(&serde_json::json!({
            "generation": "lw5",
        }));
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("not implemented"));
        let problems = DymoDriver.validate_options(&serde_json::json!({
            "generaton": "lw4",
        }));
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("generaton"));
        assert!(
            DymoDriver
                .validate_options(&serde_json::json!({"generation": "lw4"}))
                .is_empty()
        );
        assert!(
            DymoDriver
                .validate_options(&serde_json::json!({}))
                .is_empty()
        );
    }

    #[test]
    fn lw5_generation_fails_new_job_with_a_clear_error() {
        use reyin_model::ids::JobId;
        let profile = lw450_profile(serde_json::json!({"generation": "lw5"}));
        let opts = resolved(&profile);
        let setup = JobSetup {
            job: JobId::new(),
            options: opts,
            copies: 1,
            pages: None,
            title: "t".into(),
        };
        let error = match DymoDriver.new_job(&profile, &setup) {
            Err(error) => error,
            Ok(_) => panic!("lw5 generation must be rejected"),
        };
        assert_eq!(error.code, ErrorCode::EUnsupportedOption);
        assert!(error.to_string().contains("lw5"));
    }

    #[test]
    fn bad_generation_option_fails_new_job() {
        use reyin_model::ids::JobId;
        let profile = lw450_profile(serde_json::json!({"generation": "lw3"}));
        let opts = resolved(&profile);
        let setup = JobSetup {
            job: JobId::new(),
            options: opts,
            copies: 1,
            pages: None,
            title: "t".into(),
        };
        assert!(DymoDriver.new_job(&profile, &setup).is_err());
    }

    #[test]
    fn non_object_driver_options_fail_new_job() {
        use reyin_model::ids::JobId;
        let profile = lw450_profile(serde_json::json!(["lw4"]));
        let opts = resolved(&profile);
        let setup = JobSetup {
            job: JobId::new(),
            options: opts,
            copies: 1,
            pages: None,
            title: "t".into(),
        };
        assert!(DymoDriver.new_job(&profile, &setup).is_err());
    }
}
