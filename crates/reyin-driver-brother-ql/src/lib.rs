//! Brother QL raster driver for Reyin: encodes 1-bit rasters as mirrored,
//! aligned head lines (`g`/`Z` commands) inside `ESC i z` page frames for
//! Brother QL label printers (QL-5xx/7xx/8xx, two-colour QL-8xx in
//! black-only mode, QL-1100 series), and parses 32-byte `ESC i S` status
//! replies. Pure code: no I/O.
//!
//! ```
//! use reyin_driver_brother_ql::BrotherQlDriver;
//! use reyin_model::document::Language;
//! use reyin_model::driver::{Confirmation, Driver};
//!
//! let driver = BrotherQlDriver;
//! assert_eq!(driver.id(), "brother-ql");
//! assert_eq!(driver.language(), Language::BrotherRaster);
//! assert_eq!(driver.confirmation(), Confirmation::PageReplies);
//! assert!(driver.status_query().is_some());
//! assert!(driver.probe().is_some());
//! ```
//!
//! Encoding one page (62 mm continuous tape, 300 dpi):
//!
//! ```
//! use reyin_driver_brother_ql::BrotherQlDriver;
//! use reyin_model::capabilities::Features;
//! use reyin_model::driver::{Driver, JobEncoder};
//! use reyin_model::ids::JobId;
//! use reyin_model::media::MediaSize;
//! use reyin_model::options::PrintOptions;
//! use reyin_model::raster::{JobSetup, PageSetup, RasterBand};
//! use reyin_model::testing::test_profile;
//! use reyin_model::units::{Dpi, Dots, Um};
//!
//! let driver = BrotherQlDriver;
//! let mut profile = test_profile();
//! profile.driver = "brother-ql".into();
//! profile.media.resolutions = vec![Dpi::square(300)];
//! profile.media.max_width_dots = 720;
//! profile.features |= Features::CONTINUOUS;
//! let options = PrintOptions {
//!     media_size: Some(MediaSize { width: Um::from_mm(62), length: None }),
//!     ..Default::default()
//! }
//! .resolve(&driver.capabilities(&profile))
//! .expect("options resolve");
//! let setup = JobSetup {
//!     job: JobId::new(),
//!     options: options.clone(),
//!     copies: 1,
//!     pages: Some(1),
//!     title: "demo".into(),
//! };
//! let mut encoder = driver.new_job(&profile, &setup).expect("job");
//! let page = PageSetup {
//!     index: 0,
//!     width: Dots(696),
//!     length: Dots(64),
//!     dpi: options.resolution,
//!     options,
//!     last: true,
//! };
//! // One solid black row.
//! let pixels = [0xFFu8; 90];
//! let band = RasterBand { y: 0, rows: 1, width: 696, stride: 90, data: &pixels };
//! let mut out = Vec::new();
//! encoder.begin_job(&mut out).unwrap();
//! encoder.begin_page(&page, &mut out).unwrap();
//! encoder.band(&band, &mut out).unwrap();
//! encoder.end_page(&page, &mut out).unwrap();
//! encoder.end_job(&mut out).unwrap();
//! // 200 invalidate bytes + ESC @ + ESC i a 01 + page frame + ^Z.
//! assert!(out.starts_with(&[0x00; 200]));
//! assert!(out[200..].starts_with(b"\x1B@\x1Bia\x01"));
//! assert!(out.ends_with(&[0x1A]));
//! assert!(out.windows(2).any(|w| w == b"g\x00")); // a compressed row
//! ```
#![forbid(unsafe_code)]

mod job;
mod media;
mod packbits;
mod status;

pub use media::{
    HEAD_DOTS_720, HEAD_DOTS_1296, MEDIA_TYPE_CONTINUOUS, MEDIA_TYPE_DIE_CUT, MediaInfo,
    media_info, place_row,
};
pub use packbits::pack_bits;

use reyin_model::capabilities::{Capabilities, Features, IntRange};
use reyin_model::device::DeviceProfile;
use reyin_model::document::Language;
use reyin_model::driver::{
    Confirmation, Driver, Identity, JobEncoder, ProbeQuery, ReplyFraming, StatusParse, StatusQuery,
};
use reyin_model::media::{MediaKind, MediaSize};
use reyin_model::options::{MediaTracking, PrintOptions, ResolvedOptions};
use reyin_model::raster::JobSetup;
use reyin_model::status::{LoadedMedia, PrinterStatus};
use reyin_model::units::{Dots, Dpi, Um};
use reyin_model::{Error, ErrorCode};

/// The raster mode resolution across the head, in dpi.
const DPI_X: u16 = 300;
/// Every key `validate_options` understands; anything else in a profile's
/// `driver_options` is a typo or another driver's key and is reported rather
/// than silently dropped.
const KNOWN_DRIVER_OPTION_KEYS: [&str; 6] = [
    "head_bytes",
    "invalidate_bytes",
    "supports_compression",
    "supports_600dpi",
    "two_color",
    "feed_margin_dots",
];

/// The Brother QL raster driver (`id() = "brother-ql"`).
#[derive(Debug, Default, Copy, Clone)]
pub struct BrotherQlDriver;

/// Driver options parsed from the profile's `driver_options` JSON.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DriverOptions {
    /// Bytes per raster line: 90 (720-dot head) or 162 (1296-dot QL-1100).
    head_bytes: usize,
    /// Leading invalidate bytes: 200 or 400.
    invalidate_bytes: usize,
    /// Enable TIFF PackBits compression (`M 02`).
    supports_compression: bool,
    /// Support the 300×600 dpi high-resolution mode (`ESC i K` bit 6).
    supports_600dpi: bool,
    /// Two-colour printing (QL-8xx red/black). v1 prints black only.
    two_color: bool,
    /// Feed margin for continuous media, in dots (`ESC i d`).
    feed_margin_dots: u16,
}

impl Default for DriverOptions {
    fn default() -> Self {
        Self {
            head_bytes: 90,
            invalidate_bytes: 200,
            supports_compression: true,
            supports_600dpi: false,
            two_color: false,
            feed_margin_dots: 35,
        }
    }
}

impl DriverOptions {
    /// Parse `driver_options`, tolerating missing keys (defaults apply) but
    /// rejecting wrong types, wrong values and two-colour printing.
    fn parse(value: &serde_json::Value) -> Result<Self, Error> {
        let mut options = Self::default();
        let invalid = |what: &str, got: &serde_json::Value| {
            Error::new(
                ErrorCode::EUnsupportedOption,
                format!("brother-ql option {what} is invalid: {got}"),
            )
        };
        if let Some(v) = value.get("head_bytes") {
            options.head_bytes = match v.as_u64() {
                Some(90) => 90,
                Some(162) => 162,
                _ => return Err(invalid("head_bytes (expected 90 or 162)", v)),
            };
        }
        if let Some(v) = value.get("invalidate_bytes") {
            options.invalidate_bytes = match v.as_u64() {
                Some(200) => 200,
                Some(400) => 400,
                _ => return Err(invalid("invalidate_bytes (expected 200 or 400)", v)),
            };
        }
        for key in ["supports_compression", "supports_600dpi", "two_color"] {
            if let Some(v) = value.get(key) {
                match v.as_bool() {
                    Some(b) => match key {
                        "supports_compression" => options.supports_compression = b,
                        "supports_600dpi" => options.supports_600dpi = b,
                        _ => options.two_color = b,
                    },
                    None => return Err(invalid(key, v)),
                }
            }
        }
        if options.two_color {
            return Err(Error::new(
                ErrorCode::EUnsupportedOption,
                "brother-ql two_color printing is not supported yet (v1 prints black only)",
            ));
        }
        if let Some(v) = value.get("feed_margin_dots") {
            options.feed_margin_dots = match v.as_u64() {
                Some(n) if (1..=1000).contains(&n) => n as u16,
                _ => return Err(invalid("feed_margin_dots (expected 1..=1000)", v)),
            };
        }
        Ok(options)
    }
}

/// Compare the media the printer reports loaded against a resolved job, and
/// reject mismatches before a job starts.
///
/// Callers run [`BrotherQlDriver::status_query`] first and pass the parsed
/// status here. A kind mismatch (continuous vs die-cut), a width mismatch,
/// or a die-cut length mismatch is an [`ErrorCode::EUnsupportedOption`] with
/// a message like "62 mm continuous loaded, job expects 29×90 mm die-cut".
/// When the printer reports no media information the check passes.
pub fn check_media(status: &PrinterStatus, options: &ResolvedOptions) -> Result<(), Error> {
    let Some(loaded) = &status.media else {
        return Ok(());
    };
    let job = &options.media_size;
    let job_kind = media_kind(job);
    if loaded.kind.is_some() && loaded.kind != job_kind {
        return Err(media_mismatch(loaded, job));
    }
    if let Some(width) = loaded.width
        && round_mm(width) != round_mm(job.width)
    {
        return Err(media_mismatch(loaded, job));
    }
    if loaded.kind == Some(MediaKind::DieCut)
        && job_kind == Some(MediaKind::DieCut)
        && let (Some(loaded_len), Some(job_len)) = (loaded.length, job.length)
        && round_mm(loaded_len) != round_mm(job_len)
    {
        return Err(media_mismatch(loaded, job));
    }
    Ok(())
}

fn media_kind(size: &MediaSize) -> Option<MediaKind> {
    Some(if size.length.is_none() {
        MediaKind::Continuous
    } else {
        MediaKind::DieCut
    })
}

fn round_mm(um: Um) -> i32 {
    um.0.saturating_add(500) / 1000
}

fn media_mismatch(loaded: &LoadedMedia, job: &MediaSize) -> Error {
    let loaded_desc = match (loaded.width, loaded.length) {
        (Some(width), Some(length)) => {
            format!("{}x{} mm die-cut", round_mm(width), round_mm(length))
        }
        (Some(width), _) => format!("{} mm continuous", round_mm(width)),
        _ => "unknown media".to_string(),
    };
    let job_desc = match (round_mm(job.width), job.length.map(round_mm)) {
        (width, Some(length)) => format!("{width}x{length} mm die-cut"),
        (width, None) => format!("{width} mm continuous"),
    };
    Error::new(
        ErrorCode::EUnsupportedOption,
        format!("{loaded_desc} loaded, job expects {job_desc}"),
    )
}

/// Whether this driver may print values from an untrusted source (spec DRV-6, DRV-8).
///
/// `true` because the driver is raster-only: a value reaches the printer as pixels inside
/// the graphic block and never as a native text, barcode or field command, and the job
/// title is never written. The hostile-value corpus test in `tests/round_trip.rs`
/// (`hostile_corpus`) asserts this constant against the real encoder output; if that test
/// fails, set it to `false`. The emulator runs carry no firmware coverage.
pub const AUTOMATION_SAFE: bool = true;

impl Driver for BrotherQlDriver {
    fn automation_safe(&self) -> bool {
        AUTOMATION_SAFE
    }

    fn id(&self) -> &'static str {
        "brother-ql"
    }

    fn language(&self) -> Language {
        Language::BrotherRaster
    }

    fn capabilities(&self, profile: &DeviceProfile) -> Capabilities {
        // Options that fail to parse fall back to defaults; `new_job`
        // reports the problem when a job actually starts.
        let options = DriverOptions::parse(&profile.driver_options).unwrap_or_default();
        let head_dots = (options.head_bytes * 8) as u32;
        let mut resolutions: Vec<Dpi> = profile
            .media
            .resolutions
            .iter()
            .copied()
            .filter(|d| d.x == DPI_X && (d.y == DPI_X || (d.y == 600 && options.supports_600dpi)))
            .collect();
        if resolutions.is_empty() {
            resolutions.push(Dpi::square(DPI_X));
        }
        let mut media_tracking = vec![MediaTracking::Gap];
        if profile.features.contains(Features::CONTINUOUS) {
            media_tracking.push(MediaTracking::Continuous);
        }
        Capabilities {
            resolutions,
            max_width: Dots(head_dots),
            min_length: profile.media.min_length,
            max_length: profile.media.max_length,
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
                min: profile.ranges.darkness.min.clamp(0, 100),
                max: profile.ranges.darkness.max.clamp(0, 100),
                default: profile.ranges.darkness.default.clamp(0, 100),
            },
            speed_ips_x10: profile.ranges.speed_ips_x10,
            // Raster mode has no tear/media-offset commands; all settings
            // are per job (see `settings_commands`).
            tear_offset: None,
            media_offset: None,
            rolls: Vec::new(),
            // QL raster mode persists nothing.
            features: profile.features & !Features::PERSIST_SETTINGS,
            bidirectional: true,
        }
    }

    fn printable_width(
        &self,
        profile: &DeviceProfile,
        options: &ResolvedOptions,
    ) -> Result<Dots, Error> {
        let driver_options = DriverOptions::parse(&profile.driver_options)?;
        let caps = self.capabilities(profile);
        if !caps.resolutions.contains(&options.resolution) {
            return Err(Error::new(
                ErrorCode::EUnsupportedOption,
                "unsupported Brother QL resolution",
            ));
        }
        // Match begin_page's nearest-mm media selection without truncating a
        // very large physical stock width into the u16 media identifier.
        let width_mm = u16::try_from(options.media_size.width.0.saturating_add(500) / 1000)
            .map_err(|_| {
                Error::new(
                    ErrorCode::EUnsupportedOption,
                    "Brother QL media width is out of range",
                )
            })?;
        let media = media::media_info(width_mm, (driver_options.head_bytes * 8) as u32)
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::EUnsupportedOption,
                    format!("no printable-area data for {width_mm} mm Brother QL media"),
                )
            })?;
        Ok(Dots(media.printable_dots))
    }

    fn new_job(
        &self,
        profile: &DeviceProfile,
        setup: &JobSetup,
    ) -> Result<Box<dyn JobEncoder>, Error> {
        let options = DriverOptions::parse(&profile.driver_options)?;
        Ok(Box::new(job::BrotherQlJobEncoder::new(
            setup,
            &options,
            profile.features.contains(Features::CUTTER),
        )?))
    }

    fn settings_commands(
        &self,
        _profile: &DeviceProfile,
        _opts: &ResolvedOptions,
        _out: &mut Vec<u8>,
    ) -> Result<(), Error> {
        // QL raster mode keeps no persistent settings; everything is per job.
        Ok(())
    }

    fn status_query(&self) -> Option<StatusQuery> {
        Some(StatusQuery {
            request: b"\x1BiS",
            reply: ReplyFraming::Fixed(32),
            timeout_ms: 1000,
        })
    }

    fn parse_status(&self, reply: &[u8]) -> Result<StatusParse, Error> {
        status::parse_status(reply)
    }

    fn probe(&self) -> Option<ProbeQuery> {
        // Read-only: no invalidate or ESC @, which would reset printer state.
        Some(ProbeQuery {
            request: b"\x1BiS",
            reply: ReplyFraming::Fixed(32),
            timeout_ms: 1000,
        })
    }

    fn parse_probe(&self, reply: &[u8]) -> Option<Identity> {
        status::parse_probe(reply)
    }

    fn confirmation(&self) -> Confirmation {
        // The printer sends a 32-byte status with status type "printing
        // completed" after each page.
        Confirmation::PageReplies
    }

    fn calibrate_commands(&self, _out: &mut Vec<u8>) -> Option<()> {
        // QL media sensing is automatic; there is no calibration command.
        None
    }

    fn identify_commands(&self, _out: &mut Vec<u8>) -> Option<()> {
        // A raster-mode test label needs the loaded media's exact type and
        // dimensions (ESC i z), which a pure driver cannot know; `probe()`
        // identifies the printer without printing.
        None
    }

    fn validate_options(&self, options: &serde_json::Value) -> Vec<String> {
        let mut problems = Vec::new();
        if let Some(object) = options.as_object() {
            for key in object.keys() {
                if !KNOWN_DRIVER_OPTION_KEYS.contains(&key.as_str()) {
                    problems.push(format!("unknown brother-ql driver option {key}"));
                }
            }
        }
        if let Some(v) = options.get("head_bytes")
            && !matches!(v.as_u64(), Some(90) | Some(162))
        {
            problems.push(format!("head_bytes must be 90 or 162, got {v}"));
        }
        if let Some(v) = options.get("invalidate_bytes")
            && !matches!(v.as_u64(), Some(200) | Some(400))
        {
            problems.push(format!("invalidate_bytes must be 200 or 400, got {v}"));
        }
        for key in ["supports_compression", "supports_600dpi"] {
            if let Some(v) = options.get(key)
                && !v.is_boolean()
            {
                problems.push(format!("{key} must be a boolean, got {v}"));
            }
        }
        if let Some(v) = options.get("two_color") {
            match v.as_bool() {
                Some(false) => {}
                _ => problems.push("two_color must be false (v1 prints black only)".into()),
            }
        }
        if let Some(v) = options.get("feed_margin_dots")
            && !matches!(v.as_u64(), Some(1..=1000))
        {
            problems.push(format!("feed_margin_dots must be 1..=1000, got {v}"));
        }
        problems
    }
}

/// Build a short self-test label for media reported by a status query: a
/// black border frame with an inner zigzag band, sized to the media's
/// printable area on a `head_bytes`-wide head.
///
/// `Driver::identify_commands` cannot do this on its own (it has no access
/// to the loaded media): query status, parse it with
/// [`Driver::parse_status`](BrotherQlDriver), look the media up with
/// [`media_info`], and pass it here.
pub fn test_label_commands(
    head_bytes: usize,
    media: &MediaInfo,
    length_dots: u32,
    out: &mut Vec<u8>,
) -> Result<(), Error> {
    let head_dots = (head_bytes * 8) as u32;
    if media.printable_dots > head_dots {
        return Err(Error::new(
            ErrorCode::EUnsupportedOption,
            format!(
                "{} mm media needs a {}-dot head, have {head_dots}",
                media.width_mm, media.printable_dots
            ),
        ));
    }
    let options = PrintOptions {
        media_size: Some(MediaSize {
            width: Um::from_mm(i32::from(media.width_mm)),
            // Continuous tape: the label length is the print length.
            length: None,
        }),
        media_tracking: Some(MediaTracking::Continuous),
        ..Default::default()
    }
    .resolve(&test_label_capabilities(media))
    .map_err(|violations| {
        Error::new(
            ErrorCode::EUnsupportedOption,
            format!("cannot resolve test label options: {violations:?}"),
        )
    })?;
    let identify_options = DriverOptions {
        head_bytes,
        supports_compression: false,
        ..DriverOptions::default()
    };
    if length_dots > job::MAX_RASTER_LINES {
        return Err(Error::new(
            ErrorCode::EDocumentTooLarge,
            format!(
                "test label length {length_dots} dots exceeds {} raster lines",
                job::MAX_RASTER_LINES
            ),
        ));
    }
    let mut encoder = job::BrotherQlJobEncoder::new(
        &JobSetup {
            job: reyin_model::ids::JobId::new(),
            options: options.clone(),
            copies: 1,
            pages: Some(1),
            title: "identify".into(),
        },
        &identify_options,
        false,
    )?;
    let page = reyin_model::raster::PageSetup {
        index: 0,
        width: Dots(media.printable_dots),
        length: Dots(length_dots),
        dpi: Dpi::square(DPI_X),
        options,
        last: true,
    };
    // Border frame plus a zigzag band across the middle, 10 dots thick.
    let bar = 10u32;
    let width = media.printable_dots;
    let stride = head_bytes;
    let mut pixels = vec![0u8; length_dots as usize * stride];
    for y in 0..length_dots {
        let row = &mut pixels[y as usize * stride..(y as usize + 1) * stride];
        let border_row = y < bar || y + bar >= length_dots;
        let band_row = y >= length_dots / 3 && y < length_dots * 2 / 3;
        let zig = if (y / bar).is_multiple_of(2) {
            bar * 2
        } else {
            width - bar * 3
        };
        for x in 0..width {
            let edge = x < bar || x + bar >= width;
            let zig_hit = band_row && x >= zig && x < zig + bar;
            if (border_row && edge) || zig_hit {
                row[(x / 8) as usize] |= 0x80 >> (x % 8);
            }
        }
    }
    let band = reyin_model::raster::RasterBand {
        y: 0,
        rows: length_dots,
        width,
        stride,
        data: &pixels,
    };
    encoder.begin_job(out)?;
    encoder.begin_page(&page, out)?;
    encoder.band(&band, out)?;
    encoder.end_page(&page, out)?;
    encoder.end_job(out)?;
    Ok(())
}

/// Capabilities for resolving [`test_label_commands`] options without a
/// device profile.
fn test_label_capabilities(media: &MediaInfo) -> Capabilities {
    Capabilities {
        resolutions: vec![Dpi::square(DPI_X)],
        max_width: Dots(media.printable_dots),
        min_length: Um(1),
        max_length: Um::from_mm(990),
        label_modes: vec![reyin_model::options::LabelMode::TearOff],
        media_tracking: vec![MediaTracking::Continuous],
        print_methods: vec![reyin_model::options::PrintMethod::DirectThermal],
        darkness_pct: IntRange {
            min: 0,
            max: 100,
            default: 50,
        },
        speed_ips_x10: IntRange {
            min: 0,
            max: 0,
            default: 0,
        },
        tear_offset: None,
        media_offset: None,
        rolls: Vec::new(),
        features: Features::CONTINUOUS,
        bidirectional: true,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use reyin_model::ids::JobId;
    use reyin_model::options::LabelMode;
    use reyin_model::status::{PrinterState, StateReason};
    use reyin_model::testing::test_profile;

    use super::*;

    #[allow(clippy::unwrap_used)]
    fn resolved(profile: &DeviceProfile) -> ResolvedOptions {
        PrintOptions {
            media_size: Some(MediaSize {
                width: Um::from_mm(62),
                length: None,
            }),
            ..Default::default()
        }
        .resolve(&BrotherQlDriver.capabilities(profile))
        .expect("default options resolve")
    }

    #[test]
    fn capabilities_follow_the_profile() {
        let mut profile = test_profile();
        profile.driver = "brother-ql".into();
        profile.driver_options = serde_json::json!({"supports_600dpi": true});
        profile.media.resolutions = vec![
            Dpi::square(300),
            Dpi { x: 300, y: 600 },
            Dpi { x: 300, y: 900 },
        ];
        profile.media.max_width_dots = 720;
        profile.features |= Features::CONTINUOUS | Features::CUTTER | Features::PERSIST_SETTINGS;
        let caps = BrotherQlDriver.capabilities(&profile);
        assert_eq!(
            caps.resolutions,
            vec![Dpi::square(300), Dpi { x: 300, y: 600 }]
        );
        assert_eq!(caps.max_width, Dots(720));
        assert_eq!(
            caps.media_tracking,
            vec![MediaTracking::Gap, MediaTracking::Continuous]
        );
        assert!(caps.features.contains(Features::CUTTER));
        assert!(!caps.features.contains(Features::PERSIST_SETTINGS));
        assert!(caps.bidirectional);
    }

    #[test]
    fn six_hundred_dpi_requires_the_option() {
        let mut profile = test_profile();
        profile.driver = "brother-ql".into();
        profile.media.resolutions = vec![Dpi::square(300), Dpi { x: 300, y: 600 }];
        let caps = BrotherQlDriver.capabilities(&profile);
        assert_eq!(caps.resolutions, vec![Dpi::square(300)]);

        profile.driver_options = serde_json::json!({"supports_600dpi": true});
        let caps = BrotherQlDriver.capabilities(&profile);
        assert_eq!(
            caps.resolutions,
            vec![Dpi::square(300), Dpi { x: 300, y: 600 }]
        );
    }

    #[test]
    fn wide_head_grows_max_width() {
        let mut profile = test_profile();
        profile.driver = "brother-ql".into();
        profile.driver_options = serde_json::json!({"head_bytes": 162});
        let caps = BrotherQlDriver.capabilities(&profile);
        assert_eq!(caps.max_width, Dots(1296));
    }

    #[test]
    fn settings_commands_are_empty() {
        let mut profile = test_profile();
        profile.driver = "brother-ql".into();
        profile.features |= Features::CONTINUOUS;
        let opts = resolved(&profile);
        let mut out = Vec::new();
        BrotherQlDriver
            .settings_commands(&profile, &opts, &mut out)
            .unwrap();
        assert!(out.is_empty());
    }

    #[test]
    fn status_and_probe_use_the_read_only_status_request() {
        let query = BrotherQlDriver.status_query().unwrap();
        assert_eq!(query.request, b"\x1BiS");
        assert_eq!(query.reply, ReplyFraming::Fixed(32));
        assert_eq!(query.timeout_ms, 1000);
        let probe = BrotherQlDriver.probe().unwrap();
        assert_eq!(probe.request, b"\x1BiS");
        assert_eq!(probe.reply, ReplyFraming::Fixed(32));
    }

    #[test]
    fn identify_is_probe_only() {
        let mut out = Vec::new();
        assert!(BrotherQlDriver.identify_commands(&mut out).is_none());
        assert!(out.is_empty());
    }

    #[test]
    fn validate_options_reports_bad_values() {
        let problems = BrotherQlDriver.validate_options(&serde_json::json!({
            "head_bytes": 100,
            "invalidate_bytes": 3,
            "supports_compression": "yes",
            "two_color": true,
            "feed_margin_dots": 0,
            "unknown_key": 1,
        }));
        assert_eq!(problems.len(), 6, "{problems:?}");
        assert!(
            BrotherQlDriver
                .validate_options(&serde_json::json!({
                    "head_bytes": 162,
                    "invalidate_bytes": 400,
                    "supports_compression": false,
                    "supports_600dpi": true,
                    "two_color": false,
                    "feed_margin_dots": 35,
                }))
                .is_empty()
        );
    }

    #[test]
    fn bad_options_fail_new_job() {
        let mut profile = test_profile();
        profile.driver = "brother-ql".into();
        profile.features |= Features::CONTINUOUS;
        let opts = resolved(&profile);
        let setup = JobSetup {
            job: JobId::new(),
            options: opts,
            copies: 1,
            pages: Some(1),
            title: "t".into(),
        };
        for options in [
            serde_json::json!({"head_bytes": 91}),
            serde_json::json!({"invalidate_bytes": 3}),
            serde_json::json!({"two_color": true}),
            serde_json::json!({"supports_compression": "yes"}),
        ] {
            profile.driver_options = options;
            assert!(BrotherQlDriver.new_job(&profile, &setup).is_err());
        }
    }

    #[test]
    fn page_frames_match_the_spec() {
        let mut profile = test_profile();
        profile.driver = "brother-ql".into();
        profile.media.resolutions = vec![Dpi::square(300)];
        profile.features |= Features::CONTINUOUS | Features::CUTTER;
        profile.driver_options = serde_json::json!({"supports_compression": false});
        let mut opts = resolved(&profile);
        opts.label_mode = LabelMode::Cutter;
        opts.cut_every = Some(2);
        let setup = JobSetup {
            job: JobId::new(),
            options: opts.clone(),
            copies: 1,
            pages: Some(1),
            title: "t".into(),
        };
        let mut encoder = BrotherQlDriver.new_job(&profile, &setup).unwrap();
        let page = reyin_model::raster::PageSetup {
            index: 0,
            width: Dots(696),
            length: Dots(2),
            dpi: opts.resolution,
            options: opts,
            last: true,
        };
        let pixels = [0xFFu8; 90];
        let band = reyin_model::raster::RasterBand {
            y: 0,
            rows: 1,
            width: 696,
            stride: 90,
            data: &pixels,
        };
        let mut out = Vec::new();
        encoder.begin_job(&mut out).unwrap();
        encoder.begin_page(&page, &mut out).unwrap();
        encoder.band(&band, &mut out).unwrap();
        encoder.end_page(&page, &mut out).unwrap();
        encoder.end_job(&mut out).unwrap();

        let job = &out[200..];
        assert!(job.starts_with(b"\x1B@\x1Bia\x01"));
        // One page frame: ESC i z (1 raster line), ESC i M (auto cut),
        // ESC i A 2, ESC i K (cut at end), ESC i d 35, one raw row, ^Z.
        let frame = &job[6..];
        assert_eq!(
            &frame[..13],
            b"\x1Biz\x07\x0A\x3E\x00\x01\x00\x00\x00\x00\x00"
        );
        assert_eq!(&frame[13..17], b"\x1BiM\x40");
        assert_eq!(&frame[17..21], b"\x1BiA\x02");
        assert_eq!(&frame[21..25], b"\x1BiK\x08");
        assert_eq!(&frame[25..30], b"\x1Bid\x23\x00");
        assert_eq!(&frame[30..33], b"g\x00\x5A"); // 0x5A = 90 raw bytes
        assert_eq!(frame.len(), 30 + 93 + 1);
        assert_eq!(frame[frame.len() - 1], 0x1A);
    }

    #[test]
    fn pages_repeat_per_copy_with_ff_then_ctrl_z() {
        let mut profile = test_profile();
        profile.driver = "brother-ql".into();
        profile.media.resolutions = vec![Dpi::square(300)];
        profile.features |= Features::CONTINUOUS;
        let opts = resolved(&profile);
        let setup = JobSetup {
            job: JobId::new(),
            options: opts.clone(),
            copies: 3,
            pages: Some(1),
            title: "t".into(),
        };
        let mut encoder = BrotherQlDriver.new_job(&profile, &setup).unwrap();
        let page = reyin_model::raster::PageSetup {
            index: 0,
            width: Dots(8),
            length: Dots(1),
            dpi: opts.resolution,
            options: opts,
            last: true,
        };
        let pixels = [0xFFu8; 1];
        let band = reyin_model::raster::RasterBand {
            y: 0,
            rows: 1,
            width: 8,
            stride: 1,
            data: &pixels,
        };
        let mut out = Vec::new();
        encoder.begin_job(&mut out).unwrap();
        encoder.begin_page(&page, &mut out).unwrap();
        encoder.band(&band, &mut out).unwrap();
        encoder.end_page(&page, &mut out).unwrap();
        // 3 copies, each with its own ESC i z frame; intermediate copies end
        // with FF and the last with ^Z.
        let frames: Vec<usize> = out
            .windows(3)
            .enumerate()
            .filter_map(|(i, w)| (w == b"\x1Biz").then_some(i))
            .collect();
        assert_eq!(frames.len(), 3, "{out:02x?}");
        assert_eq!(out[frames[1] - 1], 0x0C);
        assert_eq!(out[frames[2] - 1], 0x0C);
        assert_eq!(out[out.len() - 1], 0x1A);
    }

    fn loaded(width_mm: i32, length_mm: Option<i32>, continuous: bool) -> PrinterStatus {
        let mut status = PrinterStatus::idle();
        status.media = Some(LoadedMedia {
            width: Some(Um::from_mm(width_mm)),
            length: length_mm.map(Um::from_mm),
            kind: Some(if continuous {
                MediaKind::Continuous
            } else {
                MediaKind::DieCut
            }),
            tracking: None,
            vendor_code: None,
        });
        status
    }

    fn options_for(size: MediaSize) -> ResolvedOptions {
        let mut profile = test_profile();
        profile.driver = "brother-ql".into();
        profile.features |= Features::CONTINUOUS;
        let caps = BrotherQlDriver.capabilities(&profile);
        PrintOptions {
            media_size: Some(size),
            ..Default::default()
        }
        .resolve(&caps)
        .expect("options resolve")
    }

    #[test]
    fn check_media_accepts_matching_media() {
        let options = options_for(MediaSize {
            width: Um::from_mm(62),
            length: None,
        });
        assert!(check_media(&loaded(62, None, true), &options).is_ok());
        let options = options_for(MediaSize {
            width: Um::from_mm(29),
            length: Some(Um::from_mm(90)),
        });
        assert!(check_media(&loaded(29, Some(90), false), &options).is_ok());
        // No media reported: pass.
        assert!(check_media(&PrinterStatus::idle(), &options).is_ok());
    }

    #[test]
    fn check_media_rejects_mismatches() {
        // 62 mm continuous loaded, job expects 29×90 mm die-cut.
        let options = options_for(MediaSize {
            width: Um::from_mm(29),
            length: Some(Um::from_mm(90)),
        });
        let error = check_media(&loaded(62, None, true), &options).unwrap_err();
        assert_eq!(error.code, ErrorCode::EUnsupportedOption);
        assert_eq!(
            error.message,
            "62 mm continuous loaded, job expects 29x90 mm die-cut"
        );

        let options = options_for(MediaSize {
            width: Um::from_mm(62),
            length: None,
        });
        let error = check_media(&loaded(29, Some(90), false), &options).unwrap_err();
        assert_eq!(error.code, ErrorCode::EUnsupportedOption);

        // Same width and kind, different length.
        let options = options_for(MediaSize {
            width: Um::from_mm(29),
            length: Some(Um::from_mm(90)),
        });
        let error = check_media(&loaded(29, Some(62), false), &options).unwrap_err();
        assert_eq!(error.code, ErrorCode::EUnsupportedOption);
    }

    #[test]
    fn test_label_prints_on_both_heads() {
        for (head_bytes, width_mm) in [(90, 62), (162, 102)] {
            let media = media_info(width_mm, (head_bytes * 8) as u32).unwrap();
            let mut out = Vec::new();
            test_label_commands(head_bytes, &media, 128, &mut out).unwrap();
            assert!(out.starts_with(&[0x00; 200]));
            assert!(out[200..].starts_with(b"\x1B@\x1Bia\x01"));
            assert!(out.ends_with(&[0x1A]));
            // Raw rows announce head_bytes; blank rows use the Z shortcut.
            let raw_row = [b'g', 0x00, head_bytes as u8];
            assert!(out.windows(3).any(|w| w == raw_row), "{out:02x?}");
        }
    }

    #[test]
    fn die_cut_length_is_checked_against_the_esc_i_z_byte() {
        let mut profile = test_profile();
        profile.driver = "brother-ql".into();
        profile.media.resolutions = vec![Dpi::square(300)];
        let caps = BrotherQlDriver.capabilities(&profile);
        let encoder_for = |length: Um| {
            let opts = PrintOptions {
                media_size: Some(MediaSize {
                    width: Um::from_mm(62),
                    length: Some(length),
                }),
                ..Default::default()
            }
            .resolve(&caps)
            .expect("options resolve");
            let setup = JobSetup {
                job: JobId::new(),
                options: opts.clone(),
                copies: 1,
                pages: Some(1),
                title: "t".into(),
            };
            let encoder = BrotherQlDriver.new_job(&profile, &setup).unwrap();
            let page = reyin_model::raster::PageSetup {
                index: 0,
                width: Dots(696),
                length: Dots(100),
                dpi: opts.resolution,
                options: opts,
                last: true,
            };
            (encoder, page)
        };

        // 255 mm fits the one-byte length field and is framed as 0xFF.
        let (mut encoder, page) = encoder_for(Um::from_mm(255));
        let mut out = Vec::new();
        encoder.begin_page(&page, &mut out).unwrap();
        encoder.end_page(&page, &mut out).unwrap();
        let frame = out.windows(3).position(|w| w == b"\x1Biz").unwrap();
        assert_eq!(&out[frame..frame + 7], b"\x1Biz\x07\x0B\x3E\xFF");

        // 255.5 mm rounds to 256 and must be rejected, not truncated to 0.
        let (mut encoder, page) = encoder_for(Um(255_500));
        let error = encoder.begin_page(&page, &mut out).unwrap_err();
        assert_eq!(error.code, ErrorCode::EUnsupportedOption);
        assert!(error.message.contains("256 mm"), "{error}");
    }

    #[test]
    fn copy_count_above_the_sanity_cap_is_rejected() {
        let mut profile = test_profile();
        profile.driver = "brother-ql".into();
        profile.features |= Features::CONTINUOUS;
        let opts = resolved(&profile);
        let mut setup = JobSetup {
            job: JobId::new(),
            options: opts,
            copies: job::MAX_COPIES + 1,
            pages: Some(1),
            title: "t".into(),
        };
        let error = BrotherQlDriver
            .new_job(&profile, &setup)
            .err()
            .expect("over-limit copies must be rejected");
        assert_eq!(error.code, ErrorCode::EInvalidDocument);

        // Zero copies fall back to one page (Brother has no native count).
        setup.copies = 0;
        let mut encoder = BrotherQlDriver.new_job(&profile, &setup).unwrap();
        let page = reyin_model::raster::PageSetup {
            index: 0,
            width: Dots(8),
            length: Dots(1),
            dpi: setup.options.resolution,
            options: setup.options.clone(),
            last: true,
        };
        let pixels = [0xFFu8; 1];
        let band = reyin_model::raster::RasterBand {
            y: 0,
            rows: 1,
            width: 8,
            stride: 1,
            data: &pixels,
        };
        let mut out = Vec::new();
        encoder.begin_job(&mut out).unwrap();
        encoder.begin_page(&page, &mut out).unwrap();
        encoder.band(&band, &mut out).unwrap();
        encoder.end_page(&page, &mut out).unwrap();
        assert_eq!(
            out.windows(3).filter(|w| w.starts_with(b"\x1Biz")).count(),
            1
        );
    }

    #[test]
    fn cut_every_above_255_is_rejected() {
        let mut profile = test_profile();
        profile.driver = "brother-ql".into();
        profile.features |= Features::CONTINUOUS | Features::CUTTER;
        let mut opts = resolved(&profile);
        opts.cut_every = Some(job::MAX_CUT_EVERY + 1);
        let setup = JobSetup {
            job: JobId::new(),
            options: opts.clone(),
            copies: 1,
            pages: Some(1),
            title: "t".into(),
        };
        let mut encoder = BrotherQlDriver.new_job(&profile, &setup).unwrap();
        let page = reyin_model::raster::PageSetup {
            index: 0,
            width: Dots(696),
            length: Dots(1),
            dpi: opts.resolution,
            options: opts,
            last: true,
        };
        let error = encoder.begin_page(&page, &mut Vec::new()).unwrap_err();
        assert_eq!(error.code, ErrorCode::EUnsupportedOption);
    }

    #[test]
    fn round_mm_saturates_instead_of_overflowing() {
        assert_eq!(round_mm(Um(i32::MAX)), i32::MAX / 1000);
        // Extreme values report a media mismatch instead of panicking in
        // debug builds on `um + 500` (core caps the stock area at resolve
        // time, so this is defensive).
        let mut options = options_for(MediaSize {
            width: Um::from_mm(62),
            length: None,
        });
        options.media_size.width = Um(i32::MAX - 400);
        assert!(check_media(&loaded(62, None, true), &options).is_err());
    }

    #[test]
    fn test_label_rejects_overlong_labels_before_allocating() {
        let media = media_info(62, HEAD_DOTS_720).unwrap();
        let error = test_label_commands(90, &media, job::MAX_RASTER_LINES + 1, &mut Vec::new())
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::EDocumentTooLarge);
    }

    #[test]
    fn band_overflow_leaves_the_page_closeable() {
        let mut profile = test_profile();
        profile.driver = "brother-ql".into();
        profile.features |= Features::CONTINUOUS;
        let opts = resolved(&profile);
        let setup = JobSetup {
            job: JobId::new(),
            options: opts.clone(),
            copies: 1,
            pages: Some(1),
            title: "t".into(),
        };
        let mut encoder = BrotherQlDriver.new_job(&profile, &setup).unwrap();
        let page = reyin_model::raster::PageSetup {
            index: 0,
            width: Dots(696),
            length: Dots(1),
            dpi: opts.resolution,
            options: opts,
            last: true,
        };
        encoder.begin_page(&page, &mut Vec::new()).unwrap();
        // A band far below the buffered page overflows the raster-line cap
        // while filling the gap before its first row.
        let pixels = [0xFFu8; 90];
        let band = reyin_model::raster::RasterBand {
            y: job::MAX_RASTER_LINES,
            rows: 1,
            width: 696,
            stride: 90,
            data: &pixels,
        };
        let error = encoder.band(&band, &mut Vec::new()).unwrap_err();
        assert_eq!(error.code, ErrorCode::EDocumentTooLarge);
        // The page is still open: end_page finishes it like the overlap
        // error path does.
        let mut out = Vec::new();
        encoder.end_page(&page, &mut out).unwrap();
        assert_eq!(out.last(), Some(&0x1A));
    }

    #[test]
    fn check_media_and_begin_page_round_lengths_the_same_way() {
        // 254.6 mm rounds to 255 mm: accepted by both the media check
        // (loaded 255 mm tape) and the page framing.
        let options = options_for(MediaSize {
            width: Um::from_mm(29),
            length: Some(Um(254_600)),
        });
        assert!(check_media(&loaded(29, Some(255), false), &options).is_ok());
        let mut profile = test_profile();
        profile.driver = "brother-ql".into();
        let setup = JobSetup {
            job: JobId::new(),
            options: options.clone(),
            copies: 1,
            pages: Some(1),
            title: "t".into(),
        };
        let mut encoder = BrotherQlDriver.new_job(&profile, &setup).unwrap();
        let page = reyin_model::raster::PageSetup {
            index: 0,
            width: Dots(306),
            length: Dots(100),
            dpi: options.resolution,
            options,
            last: true,
        };
        encoder.begin_page(&page, &mut Vec::new()).unwrap();
    }

    #[allow(clippy::unwrap_used)]
    #[test]
    fn parses_the_simulators_status_reply() {
        let reply = reyin_sim::brother::status_reply(false, true, false);
        let StatusParse::Complete(status) = BrotherQlDriver.parse_status(&reply).unwrap() else {
            panic!("expected a complete status");
        };
        assert_eq!(status.state, PrinterState::Stopped);
        assert!(status.reasons.contains(&StateReason::MediaEmpty));
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn printable_width_uses_media_table_at_both_vertical_resolutions() {
        let driver: &dyn Driver = &BrotherQlDriver;
        let mut profile = test_profile();
        profile.features |= Features::CONTINUOUS;
        profile.driver_options = serde_json::json!({"supports_600dpi": true});
        profile.media.resolutions = vec![Dpi::square(300), Dpi { x: 300, y: 600 }];
        let mut options = resolved(&profile);
        for dpi in profile.media.resolutions.iter().copied() {
            options.resolution = dpi;
            for (stock_mm, printable) in [(12, 106), (29, 306), (62, 696)] {
                options.media_size.width = Um::from_mm(stock_mm);
                assert_eq!(
                    driver.printable_width(&profile, &options).unwrap(),
                    Dots(printable)
                );
            }
        }
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn printable_width_rejects_unrepresentable_stock_resolution_and_invalid_profile() {
        let mut profile = test_profile();
        profile.features |= Features::CONTINUOUS;
        profile.media.resolutions = vec![Dpi::square(300)];
        let mut options = resolved(&profile);
        for stock in [Um(0), Um(-1000), Um::from_mm(100), Um(i32::MAX)] {
            options.media_size.width = stock;
            assert_eq!(
                BrotherQlDriver
                    .printable_width(&profile, &options)
                    .unwrap_err()
                    .code,
                ErrorCode::EUnsupportedOption
            );
        }
        options.media_size.width = Um::from_mm(62);
        for dpi in [
            Dpi::square(203),
            Dpi { x: 300, y: 600 },
            Dpi { x: 0, y: 300 },
        ] {
            options.resolution = dpi;
            assert!(BrotherQlDriver.printable_width(&profile, &options).is_err());
        }
        options.resolution = Dpi::square(300);
        profile.driver_options = serde_json::json!({"head_bytes": 1});
        assert!(BrotherQlDriver.printable_width(&profile, &options).is_err());
    }
}
