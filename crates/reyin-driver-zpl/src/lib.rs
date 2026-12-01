//! ZPL II driver for Reyin: encodes 1-bit rasters as `^GF` graphic fields
//! (Z64 or hex; ACS is not a `^GF` encoding) inside `^XA…^XZ` page formats and parses `~HS` / `~HI`
//! replies. Pure code: no I/O.
//!
//! ```
//! use reyin_driver_zpl::ZplDriver;
//! use reyin_model::driver::Driver;
//!
//! let driver = ZplDriver;
//! assert_eq!(driver.id(), "zpl");
//! assert!(driver.status_query().is_some());
//! ```
#![forbid(unsafe_code)]

pub mod escape_only;

mod encode;
mod job;
mod raw;
mod status;

pub use encode::Compression;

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

/// Widest `^PW` / longest `^LL` ZPL accepts, in dots.
const MAX_DOTS: u32 = 32_000;
/// Slowest / fastest `^PR`, in tenths of an inch per second (1–14 ips).
const SPEED_MIN_X10: i32 = 10;
const SPEED_MAX_X10: i32 = 140;
/// `^TA` range, in dots.
const TEAR_LIMIT_DOTS: i64 = 120;
/// `^LT` range, in dots.
const TOP_LIMIT_DOTS: i64 = 120;

/// The ZPL II driver (`id() = "zpl"`).
#[derive(Debug, Default, Copy, Clone)]
pub struct ZplDriver;

/// Driver options parsed from the profile's `driver_options` JSON.
struct DriverOptions {
    compression: Compression,
    use_native_copies: bool,
    save_settings_command: bool,
}

impl DriverOptions {
    fn parse(value: &serde_json::Value) -> Result<Self, Error> {
        let compression = match value.get("compression") {
            None => Compression::default(),
            Some(v) => v
                .as_str()
                .and_then(Compression::from_option)
                .ok_or_else(|| {
                    Error::new(
                        ErrorCode::EUnsupportedOption,
                        format!("unknown zpl compression option {v}"),
                    )
                })?,
        };
        let bool_or = |key: &str, default: bool| {
            value
                .get(key)
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(default)
        };
        Ok(Self {
            compression,
            use_native_copies: bool_or("use_native_copies", true),
            save_settings_command: bool_or("save_settings_command", true),
        })
    }
}

/// Micrometres to dots at `dpi`, rounded to nearest.
fn um_to_dots(um: Um, dpi: u16) -> i64 {
    (i64::from(um.0) * i64::from(dpi) + 12_700) / 25_400
}

/// Speed in whole ips for `^PR`, rounded and clamped to representable profile limits.
fn speed_ips(profile: &DeviceProfile, speed_x10: u16) -> u32 {
    let range = &profile.ranges.speed_ips_x10;
    let min = (range.min / 10 + i32::from(range.min % 10 > 0)).clamp(1, 14);
    let max = (range.max / 10).clamp(1, 14).max(min);
    ((i32::from(speed_x10) + 9) / 10).clamp(min, max) as u32
}

/// Whether this driver may print values from an untrusted source (spec DRV-6, DRV-8).
///
/// `true` because the driver is raster-only: a value reaches the printer as pixels inside
/// the graphic block and never as a native text, barcode or field command, and the job
/// title is never written. The hostile-value corpus test in `tests/round_trip.rs`
/// (`hostile_corpus`) asserts this constant against the real encoder output; if that test
/// fails, set it to `false`. The emulator runs carry no firmware coverage.
pub const AUTOMATION_SAFE: bool = true;

impl Driver for ZplDriver {
    fn automation_safe(&self) -> bool {
        AUTOMATION_SAFE
    }

    fn id(&self) -> &'static str {
        "zpl"
    }

    fn language(&self) -> Language {
        Language::Zpl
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
        let tear_limit_um = (TEAR_LIMIT_DOTS * 25_400 / i64::from(dpi_y)) as i32;
        let tear_offset = profile.ranges.tear_offset_um.map(|range| IntRange {
            min: range.min.clamp(-tear_limit_um, tear_limit_um),
            max: range.max.clamp(-tear_limit_um, tear_limit_um),
            default: range.default.clamp(-tear_limit_um, tear_limit_um),
        });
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
            tear_offset,
            media_offset: profile.ranges.media_offset_um,
            rolls: profile.rolls.clone(),
            features: profile.features,
            bidirectional: true,
        }
    }

    fn raw_filter(
        &self,
        _profile: &reyin_model::device::DeviceProfile,
    ) -> Option<reyin_model::driver::RawFilter> {
        Some(raw::check_raw)
    }

    fn native_copies(&self, profile: &DeviceProfile) -> bool {
        DriverOptions::parse(&profile.driver_options)
            .map(|options| options.use_native_copies)
            .unwrap_or(false)
    }

    fn new_job(
        &self,
        profile: &DeviceProfile,
        setup: &JobSetup,
    ) -> Result<Box<dyn JobEncoder>, Error> {
        let options = DriverOptions::parse(&profile.driver_options)?;
        Ok(Box::new(
            job::ZplJobEncoder::new(
                options.compression,
                options.use_native_copies,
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
        use reyin_model::options::{LabelMode, PrintMethod};

        let tracking = match opts.media_tracking {
            MediaTracking::Gap => 'Y',
            MediaTracking::Mark => 'M',
            MediaTracking::Continuous => 'N',
        };
        let method = match opts.print_method {
            PrintMethod::DirectThermal => 'D',
            PrintMethod::ThermalTransfer => 'T',
        };
        let mode = match opts.label_mode {
            LabelMode::TearOff => 'T',
            LabelMode::PeelOff => 'P',
            LabelMode::Cutter => 'C',
            LabelMode::CutterDelayed => 'D',
            LabelMode::Rewind => 'R',
            LabelMode::Applicator => 'A',
            LabelMode::Kiosk => 'K',
        };
        let dpi = opts.resolution;
        let top = um_to_dots(opts.media_top_offset, dpi.y).clamp(-TOP_LIMIT_DOTS, TOP_LIMIT_DOTS);
        let left = um_to_dots(opts.media_left_offset, dpi.x).clamp(-9999, 9999);
        out.extend_from_slice(
            format!(
                "^XA^MN{tracking}^MT{method}^MM{mode}^PR{}^LT{top}^LS{}^PW{}^XZ",
                speed_ips(profile, opts.speed_ips_x10),
                -left,
                profile.media.max_width_dots.min(MAX_DOTS),
            )
            .as_bytes(),
        );
        let darkness = profile
            .ranges
            .darkness
            .to_native(opts.darkness_pct)
            .clamp(0, 30);
        out.extend_from_slice(format!("~SD{darkness:02}").as_bytes());
        let tear = um_to_dots(opts.tear_offset, dpi.y).clamp(-TEAR_LIMIT_DOTS, TEAR_LIMIT_DOTS);
        out.extend_from_slice(format!("~TA{tear:+04}").as_bytes());
        let options = DriverOptions::parse(&profile.driver_options)?;
        if options.save_settings_command {
            out.extend_from_slice(b"^XA^JUS^XZ");
        }
        Ok(())
    }

    fn status_query(&self) -> Option<StatusQuery> {
        Some(StatusQuery {
            request: b"~HS",
            reply: ReplyFraming::Lines(3),
            timeout_ms: 1000,
        })
    }

    fn parse_status(&self, reply: &[u8]) -> Result<StatusParse, Error> {
        status::parse_hs(reply)
    }

    fn probe(&self) -> Option<ProbeQuery> {
        Some(ProbeQuery {
            request: b"~HI",
            reply: ReplyFraming::Lines(1),
            timeout_ms: 1000,
        })
    }

    fn parse_probe(&self, reply: &[u8]) -> Option<Identity> {
        status::parse_hi(reply)
    }

    fn confirmation(&self) -> Confirmation {
        Confirmation::BatchCounter
    }

    fn cancel_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        out.extend_from_slice(b"~JA");
        Some(())
    }

    fn feed_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        // Zebra ZPL Programming Guide, ^PH/~PH: feed one blank label.
        // Source and hardware status: docs/standards/zpl.md, recovery feed.
        out.extend_from_slice(b"~PH");
        Some(())
    }

    fn calibrate_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        out.extend_from_slice(b"~JC");
        Some(())
    }

    fn identify_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        out.extend_from_slice(b"^XA^FO20,20^A0N,32,32^FDReyin test^FS^XZ");
        Some(())
    }

    fn validate_options(&self, options: &serde_json::Value) -> Vec<String> {
        let mut problems = Vec::new();
        if let Some(v) = options.get("compression")
            && v.as_str().and_then(Compression::from_option).is_none()
        {
            problems.push(format!("compression must be \"z64\" or \"hex\", got {v}"));
        }
        for key in ["use_native_copies", "save_settings_command", "hqes"] {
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
        .resolve(&ZplDriver.capabilities(profile))
        .expect("default options resolve")
    }

    #[test]
    fn capabilities_are_clamped_to_zpl_limits() {
        let mut profile = test_profile();
        profile.media.max_width_dots = 40_000;
        profile.media.max_length = Um::from_mm(10_000);
        profile.ranges.speed_ips_x10 = IntRange {
            min: 0,
            max: 300,
            default: 40,
        };
        let caps = ZplDriver.capabilities(&profile);
        assert_eq!(caps.max_width, Dots(MAX_DOTS));
        // 32000 dots at 203 dpi ≈ 4004 mm.
        assert!(caps.max_length <= Um::from_mm(4005));
        assert_eq!(caps.speed_ips_x10.min, SPEED_MIN_X10);
        assert_eq!(caps.speed_ips_x10.max, SPEED_MAX_X10);
        assert!(caps.bidirectional);
    }

    #[test]
    fn capabilities_use_highest_y_dpi_for_dot_limits() {
        let mut profile = test_profile();
        profile.media.resolutions = vec![
            reyin_model::units::Dpi::square(203),
            reyin_model::units::Dpi::square(600),
            reyin_model::units::Dpi::square(300),
        ];
        profile.media.max_length = Um::from_mm(10_000);
        profile.ranges.tear_offset_um = Some(IntRange {
            min: -3_000_000,
            max: 3_000_000,
            default: 10_000,
        });
        let caps = ZplDriver.capabilities(&profile);
        assert_eq!(caps.max_length, Um(1_354_666));
        assert_eq!(
            caps.tear_offset,
            Some(IntRange {
                min: -5_080,
                max: 5_080,
                default: 5_080,
            })
        );
    }

    #[test]
    fn continuous_capability_follows_the_profile() {
        let mut profile = test_profile();
        let caps = ZplDriver.capabilities(&profile);
        assert_eq!(caps.features, profile.features);
        assert_eq!(
            caps.media_tracking,
            vec![MediaTracking::Gap, MediaTracking::Mark]
        );

        profile.features.insert(Features::CONTINUOUS);
        let caps = ZplDriver.capabilities(&profile);
        assert_eq!(caps.features, profile.features);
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
    #[allow(clippy::unwrap_used)]
    fn settings_commands_match_the_spec() {
        let mut profile = test_profile();
        profile.ranges.tear_offset_um = Some(IntRange {
            min: -3_000_000,
            max: 3_000_000,
            default: 0,
        });
        let mut opts = resolved(&profile);
        opts.darkness_pct = 50;
        opts.tear_offset = Um::from_mm(1); // 8 dots at 203 dpi
        let mut out = Vec::new();
        ZplDriver
            .settings_commands(&profile, &opts, &mut out)
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert_eq!(
            text,
            "^XA^MNY^MTD^MMT^PR4^LT0^LS0^PW832^XZ~SD15~TA+008^XA^JUS^XZ"
        );
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn settings_emit_zero_tear_and_skip_save_flag() {
        let mut profile = test_profile();
        profile.driver_options = serde_json::json!({"save_settings_command": false});
        let opts = resolved(&profile);
        let mut out = Vec::new();
        ZplDriver
            .settings_commands(&profile, &opts, &mut out)
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("~TA+000"));
        assert!(!text.contains("^JUS"));
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn settings_clamp_speed_to_representable_profile_maximum() {
        let mut profile = test_profile();
        profile.ranges.speed_ips_x10 = IntRange {
            min: 20,
            max: 25,
            default: 25,
        };
        let opts = resolved(&profile);
        let mut out = Vec::new();
        ZplDriver
            .settings_commands(&profile, &opts, &mut out)
            .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("^PR2^LT0"), "{text}");
    }

    #[test]
    fn validate_options_reports_bad_values() {
        let problems = ZplDriver.validate_options(&serde_json::json!({
            "compression": "rle",
            "hqes": "yes",
        }));
        assert_eq!(problems.len(), 2);
        assert_eq!(
            ZplDriver
                .validate_options(&serde_json::json!({
                    "compression": "acs",
                    "use_native_copies": false,
                }))
                .len(),
            1,
            "ACS is not a GF encoding; the option must be rejected"
        );
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn bad_compression_option_fails_new_job() {
        use reyin_model::ids::JobId;
        let mut profile = test_profile();
        profile.driver_options = serde_json::json!({"compression": "zip"});
        let opts = resolved(&profile);
        let setup = JobSetup {
            job: JobId::new(),
            options: opts,
            copies: 1,
            pages: None,
            title: "t".into(),
        };
        assert!(
            !ZplDriver.native_copies(&profile),
            "invalid profile must not promise native copies"
        );
        assert!(ZplDriver.new_job(&profile, &setup).is_err());
    }

    #[test]
    fn native_copy_capability_tracks_effective_profile() {
        let driver: &dyn Driver = &ZplDriver;
        let mut profile = test_profile();
        profile.driver_options = serde_json::json!({});
        assert!(
            driver.native_copies(&profile),
            "default profile enables native copies"
        );
        profile.driver_options = serde_json::json!({"use_native_copies": false});
        assert!(
            !driver.native_copies(&profile),
            "disabled native copies require software expansion"
        );
        profile.driver_options = serde_json::json!({"use_native_copies": true});
        assert!(driver.native_copies(&profile));
        assert_eq!(
            driver.confirmation(),
            Confirmation::BatchCounter,
            "confirmation is independent of copy capability"
        );
    }
}
