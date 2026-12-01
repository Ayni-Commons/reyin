//! ESC/POS driver for Reyin: encodes 1-bit rasters as `GS v 0` (or buffered
//! `GS ( L`) bit images for Epson-baseline receipt printers, generic BLE
//! mini printers (58 mm/80 mm) and the Phomemo M110/M120/M220 family, and
//! parses `DLE EOT` real-time status bytes and `GS I` printer-id replies.
//! Pure code: no I/O.
//!
//! ```
//! use reyin_driver_escpos::EscPosDriver;
//! use reyin_model::document::Language;
//! use reyin_model::driver::Driver;
//!
//! let driver = EscPosDriver;
//! assert_eq!(driver.id(), "escpos");
//! assert_eq!(driver.language(), Language::EscPos);
//! assert!(driver.status_query().is_some());
//! assert!(driver.probe().is_some());
//! ```
//!
//! Encoding one label page (test profile, 203 dpi, gap sensor):
//!
//! ```
//! use reyin_driver_escpos::EscPosDriver;
//! use reyin_model::driver::{Driver, JobEncoder};
//! use reyin_model::ids::JobId;
//! use reyin_model::media::MediaSize;
//! use reyin_model::options::PrintOptions;
//! use reyin_model::raster::{JobSetup, PageSetup, RasterBand};
//! use reyin_model::testing::test_profile;
//! use reyin_model::units::{Dots, Um};
//!
//! let driver = EscPosDriver;
//! let mut profile = test_profile();
//! profile.driver = "escpos".into();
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
//! // ESC @, one GS v 0 image (x = 48 bytes/row, y = 128 rows), GS FF to the next label.
//! assert_eq!(&out[..2], &[0x1B, 0x40]);
//! assert_eq!(&out[2..12], &[0x1D, 0x76, 0x30, 0, 48, 0, 128, 0, 0xFF, 0xFF]);
//! assert_eq!(&out[out.len() - 2..], &[0x1D, 0x0C]);
//! ```
#![forbid(unsafe_code)]

pub mod escape_only;

mod job;
mod raw;
mod status;

pub use status::{parse_offline_causes, parse_paper_sensor};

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

/// Widest page / longest label the reference emulator (`reyin-sim`) accepts,
/// in dots. `GS v 0` row bytes are 16-bit, so this is far below the wire limit.
const MAX_DOTS: u32 = 8192;
/// Default `max_band_rows`: BLE devices have small receive buffers.
const DEFAULT_MAX_BAND_ROWS: u32 = 255;
/// `GS v 0` row counts are 16-bit; this also bounds the buffer a band needs.
const MAX_BAND_ROWS_LIMIT: u32 = 65_535;
/// `ESC J` feed parameter is one byte.
const FEED_DOTS_LIMIT: u32 = 255;
/// Every key `validate_options` understands; anything else in a profile's
/// `driver_options` is a typo or another driver's key and is reported rather
/// than silently dropped.
const KNOWN_DRIVER_OPTION_KEYS: [&str; 7] = [
    "variant",
    "raster_command",
    "max_band_rows",
    "cut",
    "feed_after_dots",
    "density_command",
    "two_status_queries",
];

/// The ESC/POS driver (`id() = "escpos"`).
#[derive(Debug, Default, Copy, Clone)]
pub struct EscPosDriver;

/// Vendor variant selected by `driver_options.variant`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Variant {
    /// No-brand Epson clones (58 mm BLE pocket printers); Epson baseline subset.
    #[default]
    Generic,
    /// Epson TM baseline (encoding is identical to `Generic`; profile features
    /// gate `GS FF`, cuts and `GS ( L` support).
    Epson,
    /// Phomemo M110/M120/M220/M02/D30/Q30: adds density, media type and
    /// feed-to-gap vendor commands (bytes per the standard, **Verify**).
    Phomemo,
}

impl Variant {
    fn from_option(value: &str) -> Option<Self> {
        match value {
            "generic" => Some(Self::Generic),
            "epson" => Some(Self::Epson),
            "phomemo" => Some(Self::Phomemo),
            _ => None,
        }
    }
}

/// Which raster command carries the bands (`driver_options.raster_command`).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum RasterCommand {
    /// `GS v 0` normal bit image (default).
    #[default]
    GsV0,
    /// `GS ( L` function 112 store + function 50 print, for printers that
    /// require graphics buffering.
    GsL,
}

impl RasterCommand {
    fn from_option(value: &str) -> Option<Self> {
        match value {
            "gs-v-0" => Some(Self::GsV0),
            "gs-l" => Some(Self::GsL),
            _ => None,
        }
    }
}

/// Cut type at the end of a receipt page (`driver_options.cut`).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Cut {
    /// No cut command (default; the profile must also declare `cutter`).
    #[default]
    None,
    /// `GS V 0` full cut.
    Full,
    /// `GS V 1` partial cut.
    Partial,
}

impl Cut {
    fn from_option(value: &str) -> Option<Self> {
        match value {
            "none" => Some(Self::None),
            "full" => Some(Self::Full),
            "partial" => Some(Self::Partial),
            _ => None,
        }
    }
}

/// Driver options parsed from the profile's `driver_options` JSON.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DriverOptions {
    /// Vendor variant.
    variant: Variant,
    /// Raster command for bands.
    raster_command: RasterCommand,
    /// Rows per `GS v 0` / `GS ( L` image; taller bands are split.
    max_band_rows: u32,
    /// Cut type at the end of receipt/continuous pages.
    cut: Cut,
    /// Dots to feed (`ESC J`) after a receipt page, before the cut; 0 disables.
    feed_after_dots: u32,
    /// Emit the Phomemo density command from `darkness_pct`.
    phomemo_density: bool,
    /// Send `DLE EOT 4` after `DLE EOT 1` for status (contract follow-up, see
    /// the crate spec; the key is validated so profiles can set it today).
    two_status_queries: bool,
}

impl Default for DriverOptions {
    fn default() -> Self {
        Self {
            variant: Variant::default(),
            raster_command: RasterCommand::default(),
            max_band_rows: DEFAULT_MAX_BAND_ROWS,
            cut: Cut::default(),
            feed_after_dots: 0,
            phomemo_density: false,
            two_status_queries: false,
        }
    }
}

impl DriverOptions {
    pub(crate) fn parse(value: &serde_json::Value) -> Result<Self, Error> {
        if !value.is_object() {
            return Err(Error::new(
                ErrorCode::EUnsupportedOption,
                "escpos driver_options must be a JSON object",
            ));
        }
        let mut options = Self {
            variant: Variant::default(),
            raster_command: RasterCommand::default(),
            max_band_rows: DEFAULT_MAX_BAND_ROWS,
            cut: Cut::default(),
            feed_after_dots: 0,
            phomemo_density: false,
            two_status_queries: false,
        };
        if let Some(v) = value.get("variant") {
            let s = v.as_str().ok_or_else(|| {
                Error::new(
                    ErrorCode::EUnsupportedOption,
                    format!("escpos variant must be a string, got {v}"),
                )
            })?;
            options.variant = Variant::from_option(s).ok_or_else(|| {
                Error::new(
                    ErrorCode::EUnsupportedOption,
                    format!("unknown escpos variant option {v}"),
                )
            })?;
        }
        if let Some(v) = value.get("raster_command") {
            let s = v.as_str().ok_or_else(|| {
                Error::new(
                    ErrorCode::EUnsupportedOption,
                    format!("escpos raster_command must be a string, got {v}"),
                )
            })?;
            options.raster_command = RasterCommand::from_option(s).ok_or_else(|| {
                Error::new(
                    ErrorCode::EUnsupportedOption,
                    format!("unknown escpos raster_command option {v}"),
                )
            })?;
        }
        if let Some(v) = value.get("max_band_rows") {
            let n = v.as_u64().ok_or_else(|| {
                Error::new(
                    ErrorCode::EUnsupportedOption,
                    format!("escpos max_band_rows must be an integer, got {v}"),
                )
            })?;
            if !(1..=u64::from(MAX_BAND_ROWS_LIMIT)).contains(&n) {
                return Err(Error::new(
                    ErrorCode::EUnsupportedOption,
                    format!(
                        "escpos max_band_rows must be within 1 and {MAX_BAND_ROWS_LIMIT}, got {v}"
                    ),
                ));
            }
            options.max_band_rows = n as u32;
        }
        if let Some(v) = value.get("cut") {
            let s = v.as_str().ok_or_else(|| {
                Error::new(
                    ErrorCode::EUnsupportedOption,
                    format!("escpos cut must be a string, got {v}"),
                )
            })?;
            options.cut = Cut::from_option(s).ok_or_else(|| {
                Error::new(
                    ErrorCode::EUnsupportedOption,
                    format!("unknown escpos cut option {v}"),
                )
            })?;
        }
        if let Some(v) = value.get("feed_after_dots") {
            let n = v.as_u64().ok_or_else(|| {
                Error::new(
                    ErrorCode::EUnsupportedOption,
                    format!("escpos feed_after_dots must be an integer, got {v}"),
                )
            })?;
            if n > u64::from(FEED_DOTS_LIMIT) {
                return Err(Error::new(
                    ErrorCode::EUnsupportedOption,
                    format!(
                        "escpos feed_after_dots must be within 0 and {FEED_DOTS_LIMIT}, got {v}"
                    ),
                ));
            }
            options.feed_after_dots = n as u32;
        }
        options.phomemo_density = match value.get("density_command") {
            None => options.variant == Variant::Phomemo,
            Some(v) => {
                let s = v.as_str().ok_or_else(|| {
                    Error::new(
                        ErrorCode::EUnsupportedOption,
                        format!("escpos density_command must be a string, got {v}"),
                    )
                })?;
                match s {
                    "none" => false,
                    "phomemo" => {
                        if options.variant != Variant::Phomemo {
                            return Err(Error::new(
                                ErrorCode::EUnsupportedOption,
                                "escpos density_command \"phomemo\" requires variant \"phomemo\"",
                            ));
                        }
                        true
                    }
                    _ => {
                        return Err(Error::new(
                            ErrorCode::EUnsupportedOption,
                            format!("unknown escpos density_command option {v}"),
                        ));
                    }
                }
            }
        };
        if let Some(v) = value.get("two_status_queries")
            && !v.is_boolean()
        {
            return Err(Error::new(
                ErrorCode::EUnsupportedOption,
                format!("escpos two_status_queries must be a boolean, got {v}"),
            ));
        }
        options.two_status_queries = value
            .get("two_status_queries")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        Ok(options)
    }

    /// Phomemo density byte for a darkness percent, from the profile's range.
    pub(crate) fn density_byte(
        &self,
        darkness_pct: u8,
        range: reyin_model::device::DarknessRange,
    ) -> u8 {
        range.to_native(darkness_pct).clamp(0, 255) as u8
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

impl Driver for EscPosDriver {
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
        "escpos"
    }

    fn language(&self) -> Language {
        Language::EscPos
    }

    fn capabilities(&self, profile: &DeviceProfile) -> Capabilities {
        // Lenient parse: capabilities must not fail on a bad profile; the job
        // encoder reports the problem when a job actually starts.
        let options = DriverOptions::parse(&profile.driver_options).unwrap_or_default();
        let dpi_y = profile
            .media
            .resolutions
            .iter()
            .map(|d| d.y)
            .max()
            .unwrap_or(203)
            // A profile with a zero vertical resolution must not divide by
            // zero; treat it as 1 so the length clamp below stays finite.
            .max(1);
        let max_length_um = i64::from(MAX_DOTS) * 25_400 / i64::from(dpi_y);
        // ESC/POS has no universal darkness or speed command; both are reported
        // as fixed (not adjustable) unless the variant defines them.
        let darkness = if options.phomemo_density {
            IntRange {
                min: profile.ranges.darkness.min,
                max: profile.ranges.darkness.max,
                default: profile.ranges.darkness.default,
            }
        } else {
            fixed_range(profile.ranges.darkness.default)
        };
        let speed = fixed_range(profile.ranges.speed_ips_x10.default);
        let mut media_tracking = Vec::new();
        if profile.features.contains(Features::GAP_SENSOR) {
            media_tracking.push(MediaTracking::Gap);
        }
        if profile.features.contains(Features::MARK_SENSOR) {
            media_tracking.push(MediaTracking::Mark);
        }
        // Receipt stock is continuous; it is also the fallback for featureless
        // profiles (pure receipt printers declare little).
        if profile.features.contains(Features::CONTINUOUS) || media_tracking.is_empty() {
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
            darkness_pct: darkness,
            speed_ips_x10: speed,
            tear_offset: None,
            media_offset: None,
            rolls: profile.rolls.clone(),
            features: profile.features,
            // Many BLE mini printers never answer; only profiles that declare
            // `status_query` can carry replies.
            bidirectional: profile.features.contains(Features::STATUS_QUERY),
        }
    }

    fn new_job(
        &self,
        profile: &DeviceProfile,
        setup: &JobSetup,
    ) -> Result<Box<dyn JobEncoder>, Error> {
        let options = DriverOptions::parse(&profile.driver_options)?;
        Ok(Box::new(
            job::EscPosJobEncoder::new(
                options,
                setup,
                profile.ranges.darkness,
                profile.features.contains(Features::GAP_SENSOR)
                    || profile.features.contains(Features::MARK_SENSOR),
                profile.features.contains(Features::CUTTER),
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
        if options.phomemo_density {
            // Phomemo `ESC N 04 {density}` (bytes **Verify** against a lab M110;
            // the native scale comes from the profile's DarknessRange).
            out.extend_from_slice(&[
                0x1B,
                b'N',
                0x04,
                options.density_byte(opts.darkness_pct, profile.ranges.darkness),
            ]);
        }
        Ok(())
    }

    fn status_query(&self) -> Option<StatusQuery> {
        Some(StatusQuery {
            request: b"\x10\x04\x01", // DLE EOT 1: printer status
            reply: ReplyFraming::Fixed(1),
            timeout_ms: 300,
        })
    }

    fn parse_status(&self, reply: &[u8]) -> Result<StatusParse, Error> {
        status::parse_status(reply)
    }

    fn probe(&self) -> Option<ProbeQuery> {
        Some(ProbeQuery {
            request: b"\x1D\x49\x43", // GS I 67: model name
            reply: ReplyFraming::Terminator(b"\0"),
            timeout_ms: 300,
        })
    }

    fn parse_probe(&self, reply: &[u8]) -> Option<Identity> {
        status::parse_probe(reply)
    }

    fn confirmation(&self) -> Confirmation {
        // ESC/POS raster printing confirms nothing back; a label counts as
        // confirmed once written and the printer reports idle.
        Confirmation::None
    }

    fn calibrate_commands(&self, _out: &mut Vec<u8>) -> Option<()> {
        // ESC/POS has no media calibration command.
        None
    }

    fn identify_commands(&self, _out: &mut Vec<u8>) -> Option<()> {
        // No universal self-test or identify command exists in ESC/POS.
        None
    }

    fn validate_options(&self, options: &serde_json::Value) -> Vec<String> {
        let mut problems = Vec::new();
        if let Some(object) = options.as_object() {
            for key in object.keys() {
                if !KNOWN_DRIVER_OPTION_KEYS.contains(&key.as_str()) {
                    problems.push(format!("unknown escpos driver option {key}"));
                }
            }
        }
        if let Some(v) = options.get("variant")
            && v.as_str().and_then(Variant::from_option).is_none()
        {
            problems.push(format!(
                "variant must be \"generic\", \"epson\" or \"phomemo\", got {v}"
            ));
        }
        if let Some(v) = options.get("raster_command")
            && v.as_str().and_then(RasterCommand::from_option).is_none()
        {
            problems.push(format!(
                "raster_command must be \"gs-v-0\" or \"gs-l\", got {v}"
            ));
        }
        if let Some(v) = options.get("max_band_rows") {
            let ok = v
                .as_u64()
                .is_some_and(|n| (1..=u64::from(MAX_BAND_ROWS_LIMIT)).contains(&n));
            if !ok {
                problems.push(format!(
                    "max_band_rows must be within 1 and {MAX_BAND_ROWS_LIMIT}, got {v}"
                ));
            }
        }
        if let Some(v) = options.get("cut")
            && v.as_str().and_then(Cut::from_option).is_none()
        {
            problems.push(format!(
                "cut must be \"full\", \"partial\" or \"none\", got {v}"
            ));
        }
        if let Some(v) = options.get("feed_after_dots") {
            let ok = v.as_u64().is_some_and(|n| n <= u64::from(FEED_DOTS_LIMIT));
            if !ok {
                problems.push(format!(
                    "feed_after_dots must be within 0 and {FEED_DOTS_LIMIT}, got {v}"
                ));
            }
        }
        if let Some(v) = options.get("density_command")
            && v.as_str().is_none_or(|s| !matches!(s, "none" | "phomemo"))
        {
            problems.push(format!(
                "density_command must be \"none\" or \"phomemo\", got {v}"
            ));
        }
        if let Some(v) = options.get("two_status_queries")
            && !v.is_boolean()
        {
            problems.push(format!("two_status_queries must be a boolean, got {v}"));
        }
        // Cross-field check, mirroring DriverOptions::parse.
        if options.get("density_command").and_then(|v| v.as_str()) == Some("phomemo")
            && options.get("variant").and_then(|v| v.as_str()) != Some("phomemo")
        {
            problems.push("density_command \"phomemo\" requires variant \"phomemo\"".into());
        }
        problems
    }
}

/// A range collapsed to its default: reported when a setting is not adjustable.
fn fixed_range(default: i32) -> IntRange {
    IntRange {
        min: default,
        max: default,
        default,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use reyin_model::capabilities::IntRange;
    use reyin_model::ids::JobId;
    use reyin_model::testing::test_profile;

    use super::*;

    fn escpos_profile(driver_options: serde_json::Value) -> DeviceProfile {
        let mut profile = test_profile();
        profile.driver = "escpos".into();
        profile.driver_options = driver_options;
        profile
    }

    fn resolved(profile: &DeviceProfile) -> ResolvedOptions {
        reyin_model::options::PrintOptions {
            media_size: Some(reyin_model::media::MediaSize {
                width: Um::from_mm(48),
                length: Some(Um::from_mm(16)),
            }),
            ..Default::default()
        }
        .resolve(&EscPosDriver.capabilities(profile))
        .expect("default options resolve")
    }

    fn job_setup(options: ResolvedOptions, copies: u32) -> JobSetup {
        JobSetup {
            job: JobId::new(),
            options,
            copies,
            pages: Some(1),
            title: "t".into(),
        }
    }

    #[test]
    fn identity_and_queries() {
        assert_eq!(EscPosDriver.id(), "escpos");
        assert_eq!(EscPosDriver.language(), Language::EscPos);
        assert_eq!(EscPosDriver.confirmation(), Confirmation::None);
        let query = EscPosDriver.status_query().unwrap();
        assert_eq!(query.request, b"\x10\x04\x01");
        assert_eq!(query.reply, ReplyFraming::Fixed(1));
        assert_eq!(query.timeout_ms, 300);
        let probe = EscPosDriver.probe().unwrap();
        assert_eq!(probe.request, b"\x1D\x49\x43");
        assert_eq!(probe.reply, ReplyFraming::Terminator(b"\0"));
        assert_eq!(probe.timeout_ms, 300);
        let mut out = Vec::new();
        assert!(EscPosDriver.calibrate_commands(&mut out).is_none());
        assert!(EscPosDriver.identify_commands(&mut out).is_none());
        assert!(EscPosDriver.cancel_commands(&mut out).is_none());
        assert!(out.is_empty());
    }

    #[test]
    fn capabilities_clamp_and_fix_ranges() {
        let mut profile = escpos_profile(serde_json::json!({}));
        profile.media.max_width_dots = 40_000;
        profile.media.max_length = Um::from_mm(10_000);
        profile.ranges.speed_ips_x10 = IntRange {
            min: 20,
            max: 60,
            default: 40,
        };
        let caps = EscPosDriver.capabilities(&profile);
        assert_eq!(caps.max_width, Dots(MAX_DOTS));
        // 8192 dots at 203 dpi ≈ 1026 mm.
        assert!(caps.max_length <= Um::from_mm(1027));
        // No darkness/speed commands on the generic variant: fixed ranges.
        assert_eq!(
            caps.speed_ips_x10,
            IntRange {
                min: 40,
                max: 40,
                default: 40
            }
        );
        assert_eq!(
            caps.darkness_pct,
            IntRange {
                min: 50,
                max: 50,
                default: 50
            }
        );
        assert_eq!(caps.tear_offset, None);
        assert_eq!(caps.media_offset, None);
        assert!(caps.bidirectional); // test_profile has STATUS_QUERY
        // GAP_SENSOR only: gap tracking with continuous fallback absent.
        assert_eq!(caps.media_tracking, vec![MediaTracking::Gap]);
    }

    #[test]
    fn capabilities_survive_a_zero_vertical_resolution() {
        // A broken profile must not panic `capabilities()` on the dpi
        // division; a zero vertical resolution is treated as 1 dpi.
        let mut profile = escpos_profile(serde_json::json!({}));
        profile.media.resolutions = vec![reyin_model::units::Dpi { x: 203, y: 0 }];
        let caps = EscPosDriver.capabilities(&profile);
        assert!(caps.max_length > Um(0));
        // Sanity: the 203 dpi path is unchanged.
        let mut profile = escpos_profile(serde_json::json!({}));
        profile.media.resolutions = vec![reyin_model::units::Dpi { x: 203, y: 203 }];
        assert_eq!(
            EscPosDriver.capabilities(&profile).max_length,
            caps.max_length
        );
    }

    #[test]
    fn capabilities_track_profile_features() {
        let mut profile = escpos_profile(serde_json::json!({}));
        profile.features = Features::MARK_SENSOR | Features::CONTINUOUS;
        let caps = EscPosDriver.capabilities(&profile);
        assert_eq!(
            caps.media_tracking,
            vec![MediaTracking::Mark, MediaTracking::Continuous]
        );
        assert!(!caps.bidirectional); // no STATUS_QUERY: write-only link
        profile.features |= Features::GAP_SENSOR | Features::STATUS_QUERY;
        let caps = EscPosDriver.capabilities(&profile);
        assert_eq!(
            caps.media_tracking,
            vec![
                MediaTracking::Gap,
                MediaTracking::Mark,
                MediaTracking::Continuous
            ]
        );
        assert!(caps.bidirectional);
    }

    #[test]
    fn phomemo_variant_reports_adjustable_darkness() {
        let mut profile = escpos_profile(serde_json::json!({"variant": "phomemo"}));
        profile.ranges.darkness = reyin_model::device::DarknessRange {
            min: 0,
            max: 100,
            default: 50,
            native_min: 1,
            native_max: 5,
        };
        let caps = EscPosDriver.capabilities(&profile);
        assert_eq!(
            caps.darkness_pct,
            IntRange {
                min: 0,
                max: 100,
                default: 50
            }
        );
        // Speed stays fixed: the driver emits no speed command.
        assert_eq!(caps.speed_ips_x10.min, caps.speed_ips_x10.max);
    }

    #[test]
    fn settings_commands_are_empty_unless_phomemo_density() {
        let profile = escpos_profile(serde_json::json!({}));
        let opts = resolved(&profile);
        let mut out = Vec::new();
        EscPosDriver
            .settings_commands(&profile, &opts, &mut out)
            .unwrap();
        assert!(out.is_empty());

        let profile = escpos_profile(serde_json::json!({"variant": "phomemo"}));
        let mut opts = resolved(&profile);
        opts.darkness_pct = 100;
        let mut out = Vec::new();
        EscPosDriver
            .settings_commands(&profile, &opts, &mut out)
            .unwrap();
        // Native scale 0..30 maps 100 % to 30.
        assert_eq!(out, vec![0x1B, b'N', 0x04, 30]);

        let profile = escpos_profile(serde_json::json!({
            "variant": "phomemo",
            "density_command": "none"
        }));
        let mut out = Vec::new();
        EscPosDriver
            .settings_commands(&profile, &opts, &mut out)
            .unwrap();
        assert!(out.is_empty());
    }

    #[test]
    fn validate_options_reports_bad_values() {
        let problems = EscPosDriver.validate_options(&serde_json::json!({
            "variant": "star",
            "raster_command": "esc-asterisk",
            "max_band_rows": 0,
            "cut": "diagonal",
            "feed_after_dots": 300,
            "density_command": "zpl",
            "two_status_queries": "yes",
        }));
        assert_eq!(problems.len(), 7, "{problems:?}");
        let problems = EscPosDriver.validate_options(&serde_json::json!({
            "density_command": "phomemo",
        }));
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems
                .iter()
                .any(|p| p.contains("requires variant \"phomemo\"")),
            "{problems:?}"
        );
        assert!(
            EscPosDriver
                .validate_options(&serde_json::json!({
                    "variant": "phomemo",
                    "raster_command": "gs-l",
                    "max_band_rows": 100,
                    "cut": "partial",
                    "feed_after_dots": 24,
                    "density_command": "phomemo",
                    "two_status_queries": true,
                }))
                .is_empty()
        );
        // Unknown keys are reported, one message each.
        let problems = EscPosDriver.validate_options(&serde_json::json!({
            "max_band_rowz": 10,
        }));
        assert_eq!(problems.len(), 1, "{problems:?}");
    }

    #[test]
    fn bad_driver_options_fail_new_job() {
        let profile = escpos_profile(serde_json::json!({"variant": "star"}));
        let opts = resolved(&profile);
        let setup = job_setup(opts, 1);
        assert!(EscPosDriver.new_job(&profile, &setup).is_err());

        let profile = escpos_profile(serde_json::json!({"max_band_rows": 0}));
        let opts = resolved(&profile);
        let setup = job_setup(opts, 1);
        assert!(EscPosDriver.new_job(&profile, &setup).is_err());
    }

    #[test]
    fn option_parse_accepts_every_known_key() {
        let options = DriverOptions::parse(&serde_json::json!({
            "variant": "phomemo",
            "raster_command": "gs-l",
            "max_band_rows": 100,
            "cut": "partial",
            "feed_after_dots": 24,
            "density_command": "none",
            "two_status_queries": true,
        }))
        .unwrap();
        assert_eq!(options.variant, Variant::Phomemo);
        assert_eq!(options.raster_command, RasterCommand::GsL);
        assert_eq!(options.max_band_rows, 100);
        assert_eq!(options.cut, Cut::Partial);
        assert_eq!(options.feed_after_dots, 24);
        assert!(!options.phomemo_density);
        assert!(options.two_status_queries);
        // density_command defaults to phomemo on the phomemo variant.
        let options = DriverOptions::parse(&serde_json::json!({"variant": "phomemo"})).unwrap();
        assert!(options.phomemo_density);
        let options = DriverOptions::parse(&serde_json::json!({})).unwrap();
        assert!(!options.phomemo_density);
    }
}
