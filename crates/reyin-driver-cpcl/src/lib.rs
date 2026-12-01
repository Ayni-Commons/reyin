//! CPCL driver for Reyin: encodes 1-bit rasters as `CG` (binary) or `EG` (hex)
//! graphic fields inside `! … PAGE-WIDTH … PRINT` label sessions for Zebra mobile
//! printers (ZQ300/500/600, QLn, older MZ/RW) and other CPCL-compatible mobile
//! printers, and parses SGD (`! U1 getvar …`) quoted-string status and probe
//! replies. Pure code: no I/O.
//!
//! ```
//! use reyin_driver_cpcl::CpclDriver;
//! use reyin_model::document::Language;
//! use reyin_model::driver::Driver;
//!
//! let driver = CpclDriver;
//! assert_eq!(driver.id(), "cpcl");
//! assert_eq!(driver.language(), Language::Cpcl);
//! assert!(driver.status_query().is_some());
//! assert!(driver.probe().is_some());
//! ```
//!
//! Encoding one page (test profile, 203 dpi):
//!
//! ```
//! use reyin_driver_cpcl::CpclDriver;
//! use reyin_model::driver::{Driver, JobEncoder};
//! use reyin_model::ids::JobId;
//! use reyin_model::media::MediaSize;
//! use reyin_model::options::PrintOptions;
//! use reyin_model::raster::{JobSetup, PageSetup, RasterBand};
//! use reyin_model::testing::test_profile;
//! use reyin_model::units::{Dots, Um};
//!
//! let driver = CpclDriver;
//! let mut profile = test_profile();
//! profile.driver = "cpcl".into();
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
//! assert!(text.starts_with("! 0 203 203 128 2\r\nPAGE-WIDTH 384\r\n"), "{text}");
//! assert!(text.contains("CONTRAST "), "{text}");
//! assert!(text.contains("GAP-SENSE\r\n"), "{text}");
//! assert!(text.contains("CG 48 128 0 0 "), "{text}");
//! assert!(text.ends_with("FORM\r\nPRINT\r\n"), "{text}");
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

/// Widest `PAGE-WIDTH` / longest session the reference emulator (`reyin-sim`)
/// accepts, in dots. Mobile CPCL heads are far narrower; this only bounds input.
const MAX_DOTS: u32 = 8192;
/// `PRINT` quantity field accepted by the session header. Copy counts above
/// this are rejected instead of being truncated silently.
const MAX_COPIES: u32 = 999;
/// Every key `validate_options` understands; anything else in a profile's
/// `driver_options` is a typo or another driver's key and is reported rather
/// than silently dropped.
const KNOWN_DRIVER_OPTION_KEYS: [&str; 3] = ["graphics", "sgd", "tone"];

/// The CPCL driver (`id() = "cpcl"`).
#[derive(Debug, Default, Copy, Clone)]
pub struct CpclDriver;

/// Graphic encoding of `CG`/`EG` fields, from the profile's `graphics` option.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
enum Graphics {
    /// `CG`: raw binary payload (default; half the bytes on the wire).
    #[default]
    Compressed,
    /// `EG`: uppercase hex payload (safe on links that mangle control bytes).
    Expanded,
}

impl Graphics {
    /// Parse a `graphics` driver option value.
    fn from_option(value: &str) -> Option<Self> {
        match value {
            "cg" => Some(Self::Compressed),
            "eg" => Some(Self::Expanded),
            _ => None,
        }
    }
}

/// Driver options parsed from the profile's `driver_options` JSON.
#[derive(Debug, Clone)]
struct DriverOptions {
    /// `CG` (binary) or `EG` (hex) graphic fields.
    graphics: Graphics,
    /// The printer speaks SGD (`! U1 …`); enables status and probe queries.
    /// There is no encoding difference: SGD commands and CPCL sessions share
    /// the same link.
    sgd: bool,
    /// Emit `TONE {-99..200}` in the session header for fine darkness control.
    /// Only profiles for firmware that documents `TONE` should enable this.
    tone: bool,
}

impl Default for DriverOptions {
    fn default() -> Self {
        Self {
            graphics: Graphics::default(),
            sgd: true,
            tone: false,
        }
    }
}

impl DriverOptions {
    fn parse(value: &serde_json::Value) -> Result<Self, Error> {
        if !value.is_object() {
            return Err(Error::new(
                ErrorCode::EUnsupportedOption,
                "cpcl driver_options must be a JSON object",
            ));
        }
        let mut options = Self::default();
        if let Some(v) = value.get("graphics") {
            let s = v.as_str().ok_or_else(|| {
                Error::new(
                    ErrorCode::EUnsupportedOption,
                    format!("cpcl graphics must be a string, got {v}"),
                )
            })?;
            options.graphics = Graphics::from_option(s).ok_or_else(|| {
                Error::new(
                    ErrorCode::EUnsupportedOption,
                    format!("unknown cpcl graphics option {v}"),
                )
            })?;
        }
        let bool_or = |key: &str, default: bool| {
            value
                .get(key)
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(default)
        };
        options.sgd = bool_or("sgd", true);
        options.tone = bool_or("tone", false);
        Ok(options)
    }
}

/// Micrometres to dots at `dpi`, rounded to nearest.
fn um_to_dots(um: Um, dpi: u16) -> i64 {
    (i64::from(um.0) * i64::from(dpi) + 12_700) / 25_400
}

/// `CONTRAST {0..3}` from a darkness percent: four coarse steps across 0..=100.
fn contrast(pct: u8) -> u32 {
    (u32::from(pct) * 3 + 50) / 100
}

/// `TONE {-99..200}` from a darkness percent, linear across the documented range.
fn tone(pct: u8) -> i32 {
    -99 + ((i32::from(pct) * 299 + 50) / 100)
}

/// `SPEED {0..5}` from the profile's speed range and the requested speed,
/// spread linearly across the documented 0..=5 index range.
fn speed_index(range: IntRange, speed_x10: u16) -> u32 {
    let min = i64::from(range.min.clamp(0, i32::from(u16::MAX)));
    let max = i64::from(range.max.clamp(0, i32::from(u16::MAX))).max(min + 1);
    let v = i64::from(speed_x10).clamp(min, max);
    (((v - min) * 5 + (max - min) / 2) / (max - min)) as u32
}

/// Whether this driver may print values from an untrusted source (spec DRV-6, DRV-8).
///
/// `true` because the driver is raster-only: a value reaches the printer as pixels inside
/// the graphic block and never as a native text, barcode or field command, and the job
/// title is never written. The hostile-value corpus test in `tests/round_trip.rs`
/// (`hostile_corpus`) asserts this constant against the real encoder output; if that test
/// fails, set it to `false`. The emulator runs carry no firmware coverage.
pub const AUTOMATION_SAFE: bool = true;

impl Driver for CpclDriver {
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
        "cpcl"
    }

    fn language(&self) -> Language {
        Language::Cpcl
    }

    fn capabilities(&self, profile: &DeviceProfile) -> Capabilities {
        let dpi_y = profile
            .media
            .resolutions
            .iter()
            .map(|d| d.y)
            .max()
            .unwrap_or(203);
        let max_length_um = i64::from(MAX_DOTS) * 25_400 / i64::from(dpi_y);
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
            speed_ips_x10: profile.ranges.speed_ips_x10,
            tear_offset: None,
            media_offset: profile.ranges.media_offset_um,
            rolls: profile.rolls.clone(),
            features: profile.features,
            // Bluetooth SPP links carry SGD replies.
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
            job::CpclJobEncoder::new(options, setup, profile.ranges.speed_ips_x10)
                .with_raw_filter(self.raw_filter(profile)),
        ))
    }

    fn settings_commands(
        &self,
        profile: &DeviceProfile,
        _opts: &ResolvedOptions,
        _out: &mut Vec<u8>,
    ) -> Result<(), Error> {
        // CPCL applies darkness, speed and tracking per label session (see the
        // job encoding in the crate spec); the supported command subset has no
        // persistent store command, so there is nothing to send outside a job.
        DriverOptions::parse(&profile.driver_options)?;
        Ok(())
    }

    fn status_query(&self) -> Option<StatusQuery> {
        Some(StatusQuery {
            request: b"! U1 getvar \"device.status\"\r\n",
            reply: ReplyFraming::Delimited {
                open: b"\"",
                close: b"\"",
            },
            timeout_ms: 1000,
        })
    }

    fn parse_status(&self, reply: &[u8]) -> Result<StatusParse, Error> {
        status::parse_status(reply)
    }

    fn probe(&self) -> Option<ProbeQuery> {
        Some(ProbeQuery {
            request: b"! U1 getvar \"device.languages\"\r\n",
            reply: ReplyFraming::Delimited {
                open: b"\"",
                close: b"\"",
            },
            timeout_ms: 1000,
        })
    }

    fn parse_probe(&self, reply: &[u8]) -> Option<Identity> {
        status::parse_probe(reply)
    }

    fn confirmation(&self) -> Confirmation {
        Confirmation::None
    }

    fn calibrate_commands(&self, _out: &mut Vec<u8>) -> Option<()> {
        // No media-sensor calibration command exists in the supported CPCL
        // subset; Zebra mobile printers calibrate via their setup menus.
        None
    }

    fn identify_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        // A minimal session printing one line of text; doubles as a font test.
        out.extend_from_slice(
            b"! 0 203 203 200 1\r\nPAGE-WIDTH 384\r\nTEXT 10 0 10 10 REYIN TEST\r\nFORM\r\nPRINT\r\n",
        );
        Some(())
    }

    fn validate_options(&self, options: &serde_json::Value) -> Vec<String> {
        let mut problems = Vec::new();
        if let Some(object) = options.as_object() {
            for key in object.keys() {
                if !KNOWN_DRIVER_OPTION_KEYS.contains(&key.as_str()) {
                    problems.push(format!("unknown cpcl driver option {key}"));
                }
            }
        }
        if let Some(v) = options.get("graphics")
            && v.as_str().and_then(Graphics::from_option).is_none()
        {
            problems.push(format!("graphics must be \"cg\" or \"eg\", got {v}"));
        }
        for key in ["sgd", "tone"] {
            if let Some(v) = options.get(key)
                && !v.is_boolean()
            {
                problems.push(format!("{key} must be a boolean, got {v}"));
            }
        }
        problems
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use reyin_model::testing::test_profile;

    use super::*;

    #[allow(clippy::unwrap_used)]
    fn resolved(profile: &DeviceProfile) -> ResolvedOptions {
        reyin_model::options::PrintOptions {
            media_size: Some(reyin_model::media::MediaSize {
                width: Um::from_mm(48),
                length: Some(Um::from_mm(16)),
            }),
            ..Default::default()
        }
        .resolve(&CpclDriver.capabilities(profile))
        .expect("default options resolve")
    }

    #[test]
    fn contrast_maps_percent_to_four_steps() {
        assert_eq!(contrast(0), 0);
        assert_eq!(contrast(16), 0);
        assert_eq!(contrast(17), 1);
        assert_eq!(contrast(50), 2);
        assert_eq!(contrast(100), 3);
    }

    #[test]
    fn tone_spans_the_documented_range() {
        assert_eq!(tone(0), -99);
        assert_eq!(tone(50), 51); // midpoint of -99..=200 rounds to 51
        assert_eq!(tone(100), 200);
        assert!((-99..=200).contains(&tone(37)));
    }

    #[test]
    fn speed_index_spreads_the_profile_range() {
        let range = IntRange {
            min: 20,
            max: 140,
            default: 40,
        };
        assert_eq!(speed_index(range, 20), 0);
        assert_eq!(speed_index(range, 140), 5);
        assert_eq!(speed_index(range, 80), 3);
        // Out-of-range requests clamp instead of overflowing the field.
        assert_eq!(speed_index(range, 0), 0);
        assert_eq!(speed_index(range, 255), 5);
    }

    #[test]
    fn capabilities_are_clamped_to_cpcl_limits() {
        let mut profile = test_profile();
        profile.driver = "cpcl".into();
        profile.media.max_width_dots = 40_000;
        profile.media.max_length = Um::from_mm(10_000);
        let caps = CpclDriver.capabilities(&profile);
        assert_eq!(caps.max_width, Dots(MAX_DOTS));
        assert!(caps.max_length <= Um::from_mm(1026));
        // Darkness and speed are profile-defined for CPCL (CONTRAST/SPEED
        // mapping happens at encode time), so they pass through.
        assert_eq!(caps.darkness_pct.default, 50);
        assert!(caps.bidirectional);
        // CPCL has no tear-bar adjustment command in the supported subset.
        assert_eq!(caps.tear_offset, None);
    }

    #[test]
    fn continuous_capability_follows_the_profile() {
        let mut profile = test_profile();
        profile.driver = "cpcl".into();
        let caps = CpclDriver.capabilities(&profile);
        assert_eq!(
            caps.media_tracking,
            vec![MediaTracking::Gap, MediaTracking::Mark]
        );
        profile.features.insert(Features::CONTINUOUS);
        let caps = CpclDriver.capabilities(&profile);
        assert_eq!(
            caps.media_tracking,
            vec![
                MediaTracking::Gap,
                MediaTracking::Mark,
                MediaTracking::Continuous
            ]
        );
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn settings_commands_are_a_validated_no_op() {
        let mut profile = test_profile();
        profile.driver = "cpcl".into();
        let opts = resolved(&profile);
        let mut out = Vec::new();
        CpclDriver
            .settings_commands(&profile, &opts, &mut out)
            .unwrap();
        assert!(out.is_empty());
        // Unknown option values still surface here.
        profile.driver_options = serde_json::json!({"graphics": "zz"});
        let error = CpclDriver
            .settings_commands(&profile, &opts, &mut out)
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::EUnsupportedOption);
    }

    #[test]
    fn identity_and_queries() {
        assert_eq!(CpclDriver.language(), Language::Cpcl);
        assert_eq!(CpclDriver.confirmation(), Confirmation::None);
        let query = CpclDriver.status_query().unwrap();
        assert_eq!(query.request, b"! U1 getvar \"device.status\"\r\n");
        assert_eq!(
            query.reply,
            ReplyFraming::Delimited {
                open: b"\"",
                close: b"\""
            }
        );
        assert_eq!(query.timeout_ms, 1000);
        let probe = CpclDriver.probe().unwrap();
        assert_eq!(probe.request, b"! U1 getvar \"device.languages\"\r\n");
        assert_eq!(probe.timeout_ms, 1000);
        let mut out = Vec::new();
        assert!(CpclDriver.identify_commands(&mut out).is_some());
        assert!(String::from_utf8_lossy(&out).starts_with("! 0 203 203"));
        out.clear();
        assert!(CpclDriver.cancel_commands(&mut out).is_none());
        assert!(CpclDriver.calibrate_commands(&mut out).is_none());
        assert!(out.is_empty());
    }

    #[test]
    fn validate_options_reports_bad_values() {
        let problems = CpclDriver.validate_options(&serde_json::json!({
            "graphics": "zz",
            "sgd": "yes",
            "ton": true,
        }));
        assert_eq!(problems.len(), 3, "{problems:?}");
        assert!(
            CpclDriver
                .validate_options(&serde_json::json!({
                    "graphics": "eg",
                    "sgd": false,
                    "tone": true,
                }))
                .is_empty()
        );
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn bad_driver_options_fail_new_job() {
        use reyin_model::ids::JobId;
        let mut profile = test_profile();
        profile.driver = "cpcl".into();
        profile.driver_options = serde_json::json!({"graphics": "binary"});
        let opts = resolved(&profile);
        let setup = JobSetup {
            job: JobId::new(),
            options: opts,
            copies: 1,
            pages: None,
            title: "t".into(),
        };
        assert!(CpclDriver.new_job(&profile, &setup).is_err());
    }
}
