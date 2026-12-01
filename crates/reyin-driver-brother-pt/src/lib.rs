//! Brother P-touch raster driver for Reyin: encodes 1-bit rasters as mirrored,
//! aligned head lines (`g`/`Z` commands) inside `ESC i z` page frames for
//! Brother P-touch label printers (QL-5xx/7xx/8xx, two-colour QL-8xx in
//! black-only mode, QL-1100 series), and parses 32-byte `ESC i S` status
//! replies. Pure code: no I/O.
//!
//! ```
//! use reyin_driver_brother_pt::BrotherPtDriver;
//! use reyin_model::document::Language;
//! use reyin_model::driver::{Confirmation, Driver};
//!
//! let driver = BrotherPtDriver;
//! assert_eq!(driver.id(), "brother-pt");
//! assert_eq!(driver.language(), Language::BrotherRaster);
//! assert_eq!(driver.confirmation(), Confirmation::PageReplies);
//! assert!(driver.status_query().is_some());
//! assert!(driver.probe().is_some());
//! ```
//!
//! Encoding one page (12 mm laminated tape, 180 dpi):
//!
//! ```
//! use reyin_driver_brother_pt::BrotherPtDriver;
//! use reyin_model::capabilities::Features;
//! use reyin_model::driver::Driver;
//! use reyin_model::ids::JobId;
//! use reyin_model::media::MediaSize;
//! use reyin_model::options::PrintOptions;
//! use reyin_model::raster::{JobSetup, PageSetup, RasterBand};
//! use reyin_model::testing::test_profile;
//! use reyin_model::units::{Dpi, Dots, Um};
//!
//! let driver = BrotherPtDriver;
//! let mut profile = test_profile();
//! profile.driver = "brother-pt".into();
//! profile.media.resolutions = vec![Dpi::square(180)];
//! profile.media.max_width_dots = 128;
//! profile.features |= Features::CONTINUOUS;
//! let options = PrintOptions {
//!     media_size: Some(MediaSize { width: Um::from_mm(12), length: None }),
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
//!     width: Dots(70),
//!     length: Dots(1),
//!     dpi: options.resolution,
//!     options,
//!     last: true,
//! };
//! // One solid black row.
//! let pixels = [0xFFu8; 16];
//! let band = RasterBand { y: 0, rows: 1, width: 70, stride: 16, data: &pixels };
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
//! assert!(out.contains(&b'G')); // raster line
//! ```
#![forbid(unsafe_code)]

mod job;
mod media;
mod packbits;
mod status;

pub use media::{HEAD_DOTS_128, MEDIA_TYPE_LAMINATED, MediaInfo, media_info, place_row};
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
const DPI_X: u16 = 180;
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

/// The Brother P-touch raster driver (`id() = "brother-pt"`).
#[derive(Debug, Default, Copy, Clone)]
pub struct BrotherPtDriver;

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
            head_bytes: 16,
            invalidate_bytes: 200,
            supports_compression: true,
            supports_600dpi: false,
            two_color: false,
            feed_margin_dots: 14,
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
                format!("brother-pt option {what} is invalid: {got}"),
            )
        };
        if let Some(v) = value.get("head_bytes") {
            options.head_bytes = match v.as_u64() {
                Some(16) => 16,
                _ => {
                    return Err(invalid(
                        "head_bytes (only the 128-pin head is supported: 16)",
                        v,
                    ));
                }
            };
        }
        if let Some(v) = value.get("invalidate_bytes") {
            options.invalidate_bytes = match v.as_u64() {
                Some(200) => 200,
                _ => return Err(invalid("invalidate_bytes (P-touch uses 200)", v)),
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
                "brother-pt two_color printing is not supported yet (v1 prints black only)",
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
/// Callers run [`BrotherPtDriver::status_query`] first and pass the parsed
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
/// the `G` and `Z` raster lines and never as a native text, barcode or field command, and
/// the job title is never written. The hostile-value corpus test in `tests/round_trip.rs`
/// (`hostile_corpus`) asserts this constant against the real encoder output; if that test
/// fails, set it to `false`. The emulator runs carry no firmware coverage.
pub const AUTOMATION_SAFE: bool = true;

impl Driver for BrotherPtDriver {
    fn automation_safe(&self) -> bool {
        AUTOMATION_SAFE
    }

    fn id(&self) -> &'static str {
        "brother-pt"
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
        let media_tracking = vec![MediaTracking::Continuous];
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
            // P-touch raster mode persists nothing.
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
                "unsupported Brother P-touch resolution",
            ));
        }
        // Match begin_page's nearest-mm media selection without truncating a
        // very large physical stock width into the u16 media identifier.
        let width_mm = u16::try_from(options.media_size.width.0.saturating_add(500) / 1000)
            .map_err(|_| {
                Error::new(
                    ErrorCode::EUnsupportedOption,
                    "Brother P-touch media width is out of range",
                )
            })?;
        let media = media::media_info(width_mm, (driver_options.head_bytes * 8) as u32)
            .ok_or_else(|| {
                Error::new(
                    ErrorCode::EUnsupportedOption,
                    format!("no printable-area data for {width_mm} mm Brother P-touch media"),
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
        Ok(Box::new(job::BrotherPtJobEncoder::new(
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
        // P-touch raster mode keeps no persistent settings; everything is per job.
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
                    problems.push(format!("unknown brother-pt driver option {key}"));
                }
            }
        }
        if let Some(v) = options.get("head_bytes")
            && !matches!(v.as_u64(), Some(16))
        {
            problems.push(format!(
                "head_bytes must be 16 for this 128-pin slice, got {v}"
            ));
        }
        if let Some(v) = options.get("invalidate_bytes")
            && !matches!(v.as_u64(), Some(200))
        {
            problems.push(format!("invalidate_bytes must be 200 for P-touch, got {v}"));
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
/// [`Driver::parse_status`](BrotherPtDriver), look the media up with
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
    let mut encoder = job::BrotherPtJobEncoder::new(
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
            width.saturating_sub(bar * 3)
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
    use super::*;
    use reyin_model::driver::Driver;
    use reyin_model::ids::JobId;
    use reyin_model::media::MediaSize;
    use reyin_model::options::{MediaTracking, PrintOptions};
    use reyin_model::raster::{JobSetup, PageSetup, RasterBand};
    use reyin_model::testing::test_profile;
    use reyin_model::units::Um;

    fn setup(width_mm: i32, rows: u32) -> (DeviceProfile, JobSetup, PageSetup) {
        let mut profile = test_profile();
        profile.driver = "brother-pt".into();
        profile.features = Features::CONTINUOUS;
        profile.media.resolutions = vec![Dpi::square(180)];
        let driver = BrotherPtDriver;
        let options = PrintOptions {
            media_size: Some(MediaSize {
                width: Um::from_mm(width_mm),
                length: None,
            }),
            media_tracking: Some(MediaTracking::Continuous),
            ..Default::default()
        }
        .resolve(&driver.capabilities(&profile))
        .expect("options");
        let setup = JobSetup {
            job: JobId::new(),
            options: options.clone(),
            copies: 1,
            pages: Some(1),
            title: "test".into(),
        };
        let page = PageSetup {
            index: 0,
            width: Dots(driver.printable_width(&profile, &options).expect("width").0),
            length: Dots(rows),
            dpi: options.resolution,
            options,
            last: true,
        };
        (profile, setup, page)
    }

    #[test]
    fn identity_and_capabilities_follow_the_128_pin_head() {
        let (profile, setup, _) = setup(12, 1);
        let driver = BrotherPtDriver;
        assert_eq!(driver.id(), "brother-pt");
        assert_eq!(driver.language(), Language::BrotherRaster);
        assert_eq!(driver.capabilities(&profile).max_width.0, 128);
        assert_eq!(setup.options.resolution.x, 180);
    }

    #[test]
    fn page_uses_p_touch_raster_line_and_laminated_media_type() {
        let (profile, setup, page) = setup(12, 2);
        let driver = BrotherPtDriver;
        let mut encoder = driver.new_job(&profile, &setup).expect("job");
        let mut out = Vec::new();
        encoder.begin_job(&mut out).expect("begin");
        assert_eq!(out.len(), 206);
        assert_eq!(&out[200..], b"@ia");
        encoder.begin_page(&page, &mut out).expect("page");
        let pixels = [0xFFu8; 16 * 2];
        let band = RasterBand {
            y: 0,
            rows: 2,
            width: page.width.0,
            stride: 16,
            data: &pixels,
        };
        encoder.band(&band, &mut out).expect("band");
        encoder.end_page(&page, &mut out).expect("end");
        encoder.end_job(&mut out).expect("job end");
        assert!(out.windows(1).any(|w| w == b"G"));
        assert!(out.windows(3).any(|w| w == [0x1B, b'i', b'z']));
        assert!(out.contains(&0x01));
        assert_eq!(out.last(), Some(&0x1A));
    }

    #[test]
    fn blank_rows_use_zero_raster_graphics() {
        let (profile, setup, page) = setup(12, 1);
        let driver = BrotherPtDriver;
        let mut encoder = driver.new_job(&profile, &setup).expect("job");
        let mut out = Vec::new();
        encoder.begin_page(&page, &mut out).expect("page");
        let pixels = [0u8; 16];
        let band = RasterBand {
            y: 0,
            rows: 1,
            width: page.width.0,
            stride: 16,
            data: &pixels,
        };
        encoder.band(&band, &mut out).expect("band");
        encoder.end_page(&page, &mut out).expect("end page");
        assert!(out.contains(&0x5A));
    }

    #[test]
    fn status_maps_laminated_tape_to_continuous_media() {
        let mut reply = [0u8; 32];
        reply[0] = 0x80;
        reply[1] = 0x20;
        reply[2] = 0x42;
        reply[8] = 0;
        reply[9] = 0;
        reply[10] = 12;
        reply[11] = 0x01;
        reply[18] = 0;
        let status = status::parse_status(&reply).expect("status");
        let reyin_model::driver::StatusParse::Complete(status) = status else {
            panic!("expected complete status");
        };
        let media = status.media.expect("media");
        assert_eq!(media.width, Some(Um::from_mm(12)));
        assert_eq!(media.kind, Some(reyin_model::media::MediaKind::Continuous));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod golden {
    use super::*;
    use reyin_model::driver::Driver;
    use reyin_model::ids::JobId;
    use reyin_model::media::MediaSize;
    use reyin_model::options::{MediaTracking, PrintOptions};
    use reyin_model::raster::{JobSetup, PageSetup, RasterBand};
    use reyin_model::testing::test_profile;
    use reyin_model::units::Um;

    fn encoder() -> (DeviceProfile, JobSetup, PageSetup, Box<dyn JobEncoder>) {
        let mut profile = test_profile();
        profile.driver = "brother-pt".into();
        profile.features = Features::CONTINUOUS;
        profile.media.resolutions = vec![Dpi::square(180)];
        profile.driver_options = serde_json::json!({
            "head_bytes": 16,
            "invalidate_bytes": 200,
            "supports_compression": false,
            "feed_margin_dots": 14
        });
        let driver = BrotherPtDriver;
        let options = PrintOptions {
            media_size: Some(MediaSize {
                width: Um::from_mm(12),
                length: None,
            }),
            media_tracking: Some(MediaTracking::Continuous),
            ..Default::default()
        }
        .resolve(&driver.capabilities(&profile))
        .expect("options");
        let setup = JobSetup {
            job: JobId::new(),
            options: options.clone(),
            copies: 1,
            pages: Some(1),
            title: "golden".into(),
        };
        let page = PageSetup {
            index: 0,
            width: Dots(70),
            length: Dots(1),
            dpi: options.resolution,
            options,
            last: true,
        };
        let encoder = driver.new_job(&profile, &setup).expect("encoder");
        (profile, setup, page, encoder)
    }

    #[test]
    fn exact_header_and_page_frame_bytes() {
        let (_profile, _setup, page, mut encoder) = encoder();
        let mut out = Vec::new();
        encoder.begin_job(&mut out).unwrap();
        assert_eq!(out.len(), 206);
        assert_eq!(&out[..200], &[0u8; 200]);
        assert_eq!(&out[200..], b"@ia");
        let pixels = [0xFFu8; 16];
        let band = RasterBand {
            y: 0,
            rows: 1,
            width: 70,
            stride: 16,
            data: &pixels,
        };
        encoder.begin_page(&page, &mut out).unwrap();
        encoder.band(&band, &mut out).unwrap();
        encoder.end_page(&page, &mut out).unwrap();
        // ESC i z: flags 07, laminated 01, width 0C, length 00,
        // raster lines 01000000, page flag 00, last 00.
        let z = [
            0x1B, 0x69, 0x7A, 0x07, 0x01, 0x0C, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
        ];
        let pos = out
            .windows(z.len())
            .position(|w| w == z)
            .expect("golden ESC i z");
        let after = &out[pos + z.len()..];
        assert_eq!(&after[..3], b"iM");
        assert_eq!(after[3], 0);
        assert_eq!(&after[4..7], b"iK");
        assert_eq!(after[7], 0);
        assert_eq!(&after[8..11], b"id");
        assert_eq!(&after[11..13], &14u16.to_le_bytes());
        let g = after.windows(1).position(|w| w == b"G").expect("G");
        let length = u16::from_le_bytes([after[g + 1], after[g + 2]]);
        assert_eq!(length, 16);
        let media = media_info(12, HEAD_DOTS_128).expect("media");
        let mut expected = [0u8; 16];
        place_row(&mut expected, &[0xFFu8; 9], 70, &media);
        assert_eq!(&after[g + 3..g + 3 + 16], &expected);
    }

    #[test]
    fn blank_row_and_terminator_are_exact() {
        let (_profile, _setup, page, mut encoder) = encoder();
        let mut out = Vec::new();
        encoder.begin_job(&mut out).unwrap();
        let pixels = [0u8; 16];
        let band = RasterBand {
            y: 0,
            rows: 1,
            width: 70,
            stride: 16,
            data: &pixels,
        };
        encoder.begin_page(&page, &mut out).unwrap();
        encoder.band(&band, &mut out).unwrap();
        encoder.end_page(&page, &mut out).unwrap();
        assert!(out.contains(&0x5A));
        assert_eq!(out.last(), Some(&0x1A));
    }

    #[test]
    fn page_length_mismatch_and_open_page_are_rejected() {
        let (_profile, _setup, page, mut encoder) = encoder();
        let mut out = Vec::new();
        encoder.begin_job(&mut out).unwrap();
        let short_page = PageSetup {
            length: Dots(2),
            ..page.clone()
        };
        encoder.begin_page(&short_page, &mut out).unwrap();
        let pixels = [0xFFu8; 16];
        let band = RasterBand {
            y: 0,
            rows: 1,
            width: 70,
            stride: 16,
            data: &pixels,
        };
        encoder.band(&band, &mut out).unwrap();
        assert!(encoder.end_page(&short_page, &mut out).is_err());
        assert!(encoder.end_job(&mut out).is_ok());
        encoder.begin_page(&page, &mut out).unwrap();
        assert!(encoder.end_job(&mut out).is_err());
        let pixels = [0xFFu8; 16];
        let band = RasterBand {
            y: 0,
            rows: 1,
            width: 70,
            stride: 16,
            data: &pixels,
        };
        encoder.band(&band, &mut out).unwrap();
        encoder.end_page(&page, &mut out).unwrap();
        assert!(encoder.end_job(&mut out).is_ok());
    }

    #[test]
    fn malformed_band_is_rejected() {
        let (_profile, _setup, page, mut encoder) = encoder();
        let mut out = Vec::new();
        encoder.begin_page(&page, &mut out).unwrap();
        let data = [0u8; 4];
        let band = RasterBand {
            y: 0,
            rows: 1,
            width: 70,
            stride: 16,
            data: &data,
        };
        assert!(encoder.band(&band, &mut out).is_err());
    }
}
