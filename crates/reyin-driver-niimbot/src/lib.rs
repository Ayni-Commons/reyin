//! Niimbot driver for Reyin: encodes 1-bit label pages as Niimbot BLE
//! protocol packets (`SET_DIMENSION` + image rows) driven step by step
//! through [`InteractiveEncoder`](reyin_model::driver::InteractiveEncoder),
//! and parses `HEARTBEAT` / `GET_PRINT_STATUS` / `GET_INFO` / `GET_RFID`
//! replies. Pure code: no I/O.
//!
//! Niimbot B1 and D110 are the reference models; the driver speaks protocol
//! generation v1 (D110 and older firmware) and v2 (B1 and newer, with the
//! extended `START_PRINT` and `SET_DIMENSION` payloads). See the protocol
//! description in `docs/standards/niimbot.md`.
//!
//! ```
//! use reyin_driver_niimbot::NiimbotDriver;
//! use reyin_model::document::Language;
//! use reyin_model::driver::{Driver, JobEncoder};
//!
//! let driver = NiimbotDriver;
//! assert_eq!(driver.id(), "niimbot");
//! assert_eq!(driver.language(), Language::Niimbot);
//! assert!(driver.status_query().is_some());
//! assert!(driver.probe().is_some());
//!
//! // Jobs are interactive: `reyin-core` drives the request/reply steps.
//! use reyin_model::ids::JobId;
//! use reyin_model::media::MediaSize;
//! use reyin_model::options::PrintOptions;
//! use reyin_model::raster::{JobSetup, PageSetup, RasterBand};
//! use reyin_model::testing::test_profile;
//! use reyin_model::units::{Dots, Um};
//!
//! let mut profile = test_profile();
//! profile.driver = "niimbot".into();
//! profile.driver_options = serde_json::json!({"protocol_generation": "v1"});
//! let options = PrintOptions {
//!     media_size: Some(MediaSize { width: Um::from_mm(12), length: Some(Um::from_mm(20)) }),
//!     ..Default::default()
//! }
//!     .resolve(&driver.capabilities(&profile))
//!     .expect("options resolve");
//! let setup = JobSetup {
//!     job: JobId::new(),
//!     options: options.clone(),
//!     copies: 1,
//!     pages: Some(1),
//!     title: "demo".into(),
//! };
//! let mut encoder = driver.new_job(&profile, &setup).expect("job");
//! let interactive = encoder.interactive().expect("niimbot is interactive");
//! // The first step is SET_LABEL_DENSITY.
//! let step = interactive.next_step(None).expect("a step").expect("not done");
//! assert_eq!(&step.send[..4], &[0x55, 0x55, 0x21, 0x01]);
//! ```
#![forbid(unsafe_code)]

pub mod packet;

mod job;

pub use job::MAX_DOTS;

use reyin_model::capabilities::{Capabilities, IntRange};
use reyin_model::device::DeviceProfile;
use reyin_model::document::Language;
use reyin_model::driver::{
    Confirmation, Driver, Identity, JobEncoder, ProbeQuery, StatusParse, StatusQuery,
};
use reyin_model::options::MediaTracking;
use reyin_model::raster::JobSetup;
use reyin_model::status::{PrinterState, PrinterStatus};
use reyin_model::units::{Dots, Um};
use reyin_model::{Error, ErrorCode};

use crate::packet::info_key;

/// The `HEARTBEAT` status request (`Advanced1`, protocol version < 3).
const HEARTBEAT_REQUEST: &[u8] = &[0x55, 0x55, 0xDC, 0x01, 0x01, 0xDC, 0xAA, 0xAA];
/// The `GET_INFO` probe request, asking for the software version.
const PROBE_REQUEST: &[u8] = &[
    0x55,
    0x55,
    0x40,
    0x01,
    info_key::SOFTWARE_VERSION,
    0x49,
    0xAA,
    0xAA,
];
/// Status and probe reply timeout.
const QUERY_TIMEOUT_MS: u32 = 1000;
/// Highest density the driver accepts in `driver_options` (`density_max`).
pub(crate) const MAX_DENSITY: u8 = 5;

/// Protocol generation: which `START_PRINT` / `SET_DIMENSION` payloads to use.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum ProtocolGeneration {
    /// 1-byte `START_PRINT`, 4-byte `SET_DIMENSION`, copies as repeated
    /// pages (D110 and older firmware).
    #[default]
    V1,
    /// 7-byte `START_PRINT` with the total page count, 6-byte
    /// `SET_DIMENSION` and `SET_QUANTITY` (B1 and newer firmware).
    V2,
}

impl ProtocolGeneration {
    /// Parse the `protocol_generation` driver option (`"v1"` / `"v2"`).
    fn from_option(value: Option<&serde_json::Value>) -> Result<Self, Error> {
        match value {
            None => Ok(Self::V1),
            Some(v) => match v.as_str() {
                Some("v1") => Ok(Self::V1),
                Some("v2") => Ok(Self::V2),
                _ => Err(Error::new(
                    ErrorCode::EUnsupportedOption,
                    format!("niimbot protocol_generation must be \"v1\" or \"v2\", got {v}"),
                )),
            },
        }
    }
}

/// Driver options parsed from the profile's `driver_options` JSON.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct DriverOptions {
    generation: ProtocolGeneration,
    max_width_dots: u32,
    density_max: u8,
}

impl DriverOptions {
    /// Default print head width, in dots (D11/D110 at 203 dpi).
    const DEFAULT_MAX_WIDTH_DOTS: u32 = 96;
    /// Default highest density (D series).
    const DEFAULT_DENSITY_MAX: u8 = 3;

    fn parse(value: &serde_json::Value) -> Result<Self, Error> {
        let generation = ProtocolGeneration::from_option(value.get("protocol_generation"))?;
        let number =
            |key: &str, default: u64, range: std::ops::RangeInclusive<u64>| match value.get(key) {
                None => Ok(default),
                Some(v) => {
                    let n = v.as_u64().ok_or_else(|| {
                        Error::new(
                            ErrorCode::EUnsupportedOption,
                            format!("niimbot {key} must be a positive integer, got {v}"),
                        )
                    })?;
                    if range.contains(&n) {
                        Ok(n)
                    } else {
                        Err(Error::new(
                            ErrorCode::EUnsupportedOption,
                            format!("niimbot {key} must be in {range:?}, got {n}"),
                        ))
                    }
                }
            };
        Ok(Self {
            generation,
            max_width_dots: number(
                "max_width_dots",
                u64::from(Self::DEFAULT_MAX_WIDTH_DOTS),
                8..=u64::from(MAX_DOTS),
            )? as u32,
            density_max: number(
                "density_max",
                u64::from(Self::DEFAULT_DENSITY_MAX),
                1..=u64::from(MAX_DENSITY),
            )? as u8,
        })
    }
}

/// The Niimbot driver (`id() = "niimbot"`).
#[derive(Debug, Default, Copy, Clone)]
pub struct NiimbotDriver;

/// Whether this driver may print values from an untrusted source (spec DRV-6, DRV-8).
///
/// `true` because the driver is raster-only: a value reaches the printer as pixels inside
/// the graphic block and never as a native text, barcode or field command, and the job
/// title is never written. The hostile-value corpus test in `tests/round_trip.rs`
/// (`hostile_corpus`) asserts this constant against the real encoder output; if that test
/// fails, set it to `false`. The emulator runs carry no firmware coverage.
pub const AUTOMATION_SAFE: bool = true;

impl Driver for NiimbotDriver {
    fn automation_safe(&self) -> bool {
        AUTOMATION_SAFE
    }

    fn id(&self) -> &'static str {
        "niimbot"
    }

    fn language(&self) -> Language {
        Language::Niimbot
    }

    fn capabilities(&self, profile: &DeviceProfile) -> Capabilities {
        let options = DriverOptions::parse(&profile.driver_options).unwrap_or(DriverOptions {
            generation: ProtocolGeneration::V1,
            max_width_dots: DriverOptions::DEFAULT_MAX_WIDTH_DOTS,
            density_max: DriverOptions::DEFAULT_DENSITY_MAX,
        });
        // Zero-dpi entries are ignored for the dot math: a profile that
        // lists one is malformed, and dividing by it would panic.
        let dpi_y = profile
            .media
            .resolutions
            .iter()
            .map(|d| d.y)
            .filter(|&d| d > 0)
            .max()
            .unwrap_or(203);
        let max_length_um = i64::from(MAX_DOTS) * 25_400 / i64::from(dpi_y);
        let mut media_tracking = vec![MediaTracking::Gap, MediaTracking::Mark];
        if profile
            .features
            .contains(reyin_model::capabilities::Features::CONTINUOUS)
        {
            media_tracking.push(MediaTracking::Continuous);
        }
        Capabilities {
            resolutions: profile.media.resolutions.clone(),
            max_width: Dots(profile.media.max_width_dots.min(options.max_width_dots)),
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
            // The printer's native density scale is 1..=density_max.
            darkness_pct: IntRange {
                min: 0,
                max: 100,
                default: profile.ranges.darkness.default.clamp(0, 100),
            },
            speed_ips_x10: profile.ranges.speed_ips_x10,
            tear_offset: None,
            media_offset: None,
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
        // Map darkness percent onto the printer's native density scale
        // (1..=density_max), rounding to nearest.
        let pct = i64::from(setup.options.darkness_pct.min(100));
        let density = (1 + (pct * i64::from(options.density_max - 1) + 50) / 100) as u8;
        Ok(Box::new(job::NiimbotJobEncoder::new(
            job::JobConfig {
                generation: options.generation,
                density,
                max_width_dots: options.max_width_dots,
            },
            setup,
        )?))
    }

    fn settings_commands(
        &self,
        _profile: &DeviceProfile,
        _opts: &reyin_model::options::ResolvedOptions,
        _out: &mut Vec<u8>,
    ) -> Result<(), Error> {
        // Niimbot has no persistent job-outside settings commands: density
        // and label type are negotiated per job inside the interactive walk.
        Ok(())
    }

    fn status_query(&self) -> Option<StatusQuery> {
        Some(StatusQuery {
            request: HEARTBEAT_REQUEST,
            reply: packet::reply_framing(),
            timeout_ms: QUERY_TIMEOUT_MS,
        })
    }

    fn parse_status(&self, reply: &[u8]) -> Result<StatusParse, Error> {
        let frame = match packet::parse_frame(reply) {
            Ok(frame) => frame,
            Err(error) => {
                // A prefix of a packet needs more bytes; a buffer that holds
                // the whole declared frame but fails validation is corrupt.
                let incomplete = reply.len() < 7
                    || (reply.starts_with(&packet::HEAD)
                        && reply.len() < 7 + usize::from(reply[3]));
                return if incomplete {
                    Ok(StatusParse::NeedMore)
                } else {
                    Err(error)
                };
            }
        };
        use packet::{GET_PRINT_STATUS, HEARTBEAT, error_reason};
        let mut status = match frame.command {
            HEARTBEAT | 0xDD | 0xD9 | 0xDE | 0xDF => {
                packet::parse_heartbeat(frame.command, frame.payload).to_status(reply)
            }
            GET_PRINT_STATUS | 0xB3 => {
                let print_status = packet::parse_print_status(frame.payload);
                let mut status = reyin_model::status::PrinterStatus {
                    state: PrinterState::Processing,
                    labels_printed: Some(u64::from(print_status.pages_completed)),
                    page_completed: true,
                    ..PrinterStatus::idle()
                };
                // The documented layout carries a single error-code byte.
                if let Some(error) = print_status.error
                    && error != 0
                {
                    status.state = PrinterState::Stopped;
                    status.reasons.insert(error_reason(error));
                }
                status
            }
            // The printer announces an error while printing.
            0xDB => {
                let mut status = PrinterStatus::idle();
                status.state = PrinterState::Stopped;
                if let Some(&code) = frame.payload.first() {
                    status.reasons.insert(error_reason(code));
                    if code == 0x02 {
                        status
                            .reasons
                            .insert(reyin_model::status::StateReason::MediaNeeded);
                    }
                } else {
                    status
                        .reasons
                        .insert(reyin_model::status::StateReason::Other(
                            "niimbot-error".into(),
                        ));
                }
                status
            }
            other => {
                return Err(Error::new(
                    ErrorCode::ETransportPipe,
                    format!("unexpected Niimbot reply {other:#04X} to a status query"),
                ));
            }
        };
        status.raw = Some(bytes::Bytes::copy_from_slice(reply));
        Ok(StatusParse::Complete(status))
    }

    fn probe(&self) -> Option<ProbeQuery> {
        Some(ProbeQuery {
            request: PROBE_REQUEST,
            reply: packet::reply_framing(),
            timeout_ms: QUERY_TIMEOUT_MS,
        })
    }

    fn parse_probe(&self, reply: &[u8]) -> Option<Identity> {
        let frame = packet::parse_frame(reply).ok()?;
        // The simulator echoes the request command; firmware replies with
        // 0x40 + key. Only key replies carry identity.
        if (0x41..=0x4F).contains(&frame.command) {
            return packet::parse_info_reply(&frame);
        }
        None
    }

    fn confirmation(&self) -> Confirmation {
        Confirmation::PageReplies
    }

    fn calibrate_commands(&self, _out: &mut Vec<u8>) -> Option<()> {
        // `LabelPositioningCalibration` (0x8E) is not modelled by the
        // simulator and is unverified on hardware; not emitted.
        None
    }

    fn identify_commands(&self, _out: &mut Vec<u8>) -> Option<()> {
        // `PrintTestPage` (0x5A) is not modelled by the simulator and is
        // unverified on hardware; not emitted.
        None
    }

    fn validate_options(&self, options: &serde_json::Value) -> Vec<String> {
        let mut problems = Vec::new();
        match options.get("protocol_generation") {
            None => {}
            Some(v) if v.as_str().is_some_and(|s| s == "v1" || s == "v2") => {}
            Some(v) => problems.push(format!(
                "protocol_generation must be \"v1\" or \"v2\", got {v}"
            )),
        }
        for (key, range) in [
            ("max_width_dots", 8u64..=u64::from(MAX_DOTS)),
            ("density_max", 1u64..=u64::from(MAX_DENSITY)),
        ] {
            if let Some(v) = options.get(key)
                && !v.as_u64().is_some_and(|n| range.contains(&n))
            {
                problems.push(format!("{key} must be an integer in {range:?}, got {v}"));
            }
        }
        problems
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use reyin_model::capabilities::{Features, IntRange};
    use reyin_model::driver::ReplyFraming;
    use reyin_model::options::PrintOptions;
    use reyin_model::status::{PrinterState, StateReason};
    use reyin_model::testing::test_profile;
    use reyin_model::units::Dpi;

    use super::*;

    fn profile_with(options: serde_json::Value) -> DeviceProfile {
        let mut profile = test_profile();
        profile.driver = "niimbot".into();
        profile.driver_options = options;
        profile
    }

    fn resolved(profile: &DeviceProfile) -> reyin_model::options::ResolvedOptions {
        PrintOptions {
            media_size: Some(reyin_model::media::MediaSize {
                width: Um::from_mm(12),
                length: Some(Um::from_mm(20)),
            }),
            ..Default::default()
        }
        .resolve(&NiimbotDriver.capabilities(profile))
        .unwrap()
    }

    #[test]
    fn capabilities_are_clamped_to_the_head_and_density() {
        let mut profile = test_profile();
        profile.media.max_width_dots = 384;
        profile.media.max_length = Um::from_mm(10_000);
        profile.features |= Features::CONTINUOUS;
        let caps = NiimbotDriver.capabilities(&profile);
        // Default max_width_dots is 96 (D-series head).
        assert_eq!(caps.max_width, Dots(96));
        assert_eq!(
            caps.darkness_pct,
            IntRange {
                min: 0,
                max: 100,
                default: 50,
            }
        );
        assert_eq!(
            caps.media_tracking,
            vec![
                MediaTracking::Gap,
                MediaTracking::Mark,
                MediaTracking::Continuous
            ]
        );
        // 8192 dots at 203 dpi ≈ 1025 mm.
        assert!(caps.max_length <= Um::from_mm(1026));

        let profile = profile_with(serde_json::json!({
            "max_width_dots": 384,
            "density_max": 5,
        }));
        let caps = NiimbotDriver.capabilities(&profile);
        assert_eq!(caps.max_width, Dots(384));
        assert_eq!(caps.darkness_pct.max, 100);
        assert!(!caps.features.contains(Features::PERSIST_SETTINGS));
    }

    #[test]
    fn capabilities_ignore_zero_dpi_entries() {
        // A malformed profile listing only zero resolutions must not divide
        // by zero; the dot math falls back to 203 dpi.
        let mut profile = test_profile();
        profile.media.resolutions = vec![Dpi::square(0)];
        profile.media.max_length = Um::from_mm(10_000);
        let caps = NiimbotDriver.capabilities(&profile);
        assert_eq!(
            caps.max_length,
            Um((i64::from(MAX_DOTS) * 25_400 / 203) as i32),
            "8192 dots at the fallback 203 dpi"
        );
    }

    #[test]
    fn validate_options_reports_bad_values() {
        let problems = NiimbotDriver.validate_options(&serde_json::json!({
            "protocol_generation": "v3",
            "max_width_dots": 0,
            "density_max": 9,
        }));
        assert_eq!(problems.len(), 3);
        // `new_job` rejects max_width_dots below 8; validate_options agrees.
        assert_eq!(
            NiimbotDriver
                .validate_options(&serde_json::json!({"max_width_dots": 7}))
                .len(),
            1
        );
        assert!(
            NiimbotDriver
                .validate_options(&serde_json::json!({
                    "protocol_generation": "v2",
                    "max_width_dots": 384,
                    "density_max": 5,
                }))
                .is_empty()
        );
    }

    #[test]
    fn bad_options_fail_new_job() {
        let profile = profile_with(serde_json::json!({"protocol_generation": "v3"}));
        let setup = JobSetup {
            job: reyin_model::ids::JobId::new(),
            options: resolved(&profile),
            copies: 1,
            pages: Some(1),
            title: "t".into(),
        };
        assert!(NiimbotDriver.new_job(&profile, &setup).is_err());
    }

    #[test]
    fn density_maps_from_percent_to_native_scale() {
        for (density_max, pct, expected) in [(3u8, 0u8, 1u8), (3, 50, 2), (3, 100, 3), (5, 100, 5)]
        {
            let profile = profile_with(serde_json::json!({
                "max_width_dots": 96,
                "density_max": density_max,
            }));
            let mut options = resolved(&profile);
            options.darkness_pct = pct;
            let setup = JobSetup {
                job: reyin_model::ids::JobId::new(),
                options,
                copies: 1,
                pages: Some(1),
                title: "t".into(),
            };
            let mut encoder = NiimbotDriver.new_job(&profile, &setup).unwrap();
            let step = encoder
                .interactive()
                .unwrap()
                .next_step(None)
                .unwrap()
                .unwrap();
            assert_eq!(
                step.send,
                packet::frame(packet::SET_LABEL_DENSITY, &[expected]).unwrap()
            );
        }
    }

    #[test]
    fn status_query_and_probe_are_framed_packets() {
        let query = NiimbotDriver.status_query().unwrap();
        assert_eq!(query.request, HEARTBEAT_REQUEST);
        assert_eq!(
            query.reply,
            ReplyFraming::LengthPrefixed {
                offset: 3,
                width: 1,
                big_endian: true,
                extra: 7,
            }
        );
        let probe = NiimbotDriver.probe().unwrap();
        assert_eq!(probe.request[2], packet::GET_INFO);
        assert_eq!(probe.request[4], info_key::SOFTWARE_VERSION);
    }

    #[test]
    fn parse_status_dispatches_on_the_reply_command() {
        // Simulator-style heartbeat echo: complete, nothing known.
        let reply = packet::frame(packet::HEARTBEAT, &[]).unwrap();
        let StatusParse::Complete(status) = NiimbotDriver.parse_status(&reply).unwrap() else {
            panic!("expected a complete status");
        };
        assert_eq!(status.state, PrinterState::Idle);
        assert!(status.reasons.is_empty());

        // B1 heartbeat with the lid open.
        let mut payload = vec![0u8; 9];
        payload.extend_from_slice(&[1, 77, 0, 1]);
        let reply = packet::frame(0xDD, &payload).unwrap();
        let StatusParse::Complete(status) = NiimbotDriver.parse_status(&reply).unwrap() else {
            panic!("expected a complete status");
        };
        assert!(status.reasons.contains(&StateReason::CoverOpen));
        assert_eq!(status.state, PrinterState::Stopped);

        // Print-status reply: counter and completion signal.
        let reply = packet::frame(packet::GET_PRINT_STATUS, &[0, 4]).unwrap();
        let StatusParse::Complete(status) = NiimbotDriver.parse_status(&reply).unwrap() else {
            panic!("expected a complete status");
        };
        assert_eq!(status.labels_printed, Some(4));
        assert!(status.page_completed);

        // Print-status error: out of paper. The documented layout carries a
        // single error-code byte, so the reasons set is exactly the one
        // mapped reason — no spurious `niimbot-error-0x00` entry.
        let mut payload = vec![0u8; 10];
        payload[9] = 0x02;
        let reply = packet::frame(0xB3, &payload).unwrap();
        let StatusParse::Complete(status) = NiimbotDriver.parse_status(&reply).unwrap() else {
            panic!("expected a complete status");
        };
        assert_eq!(
            status.reasons,
            std::collections::BTreeSet::from([StateReason::MediaEmpty])
        );

        // Printer error announcement.
        let reply = packet::frame(0xDB, &[0x01]).unwrap();
        let StatusParse::Complete(status) = NiimbotDriver.parse_status(&reply).unwrap() else {
            panic!("expected a complete status");
        };
        assert!(status.reasons.contains(&StateReason::CoverOpen));

        // Truncated heartbeat: more bytes are coming.
        let StatusParse::NeedMore = NiimbotDriver.parse_status(&HEARTBEAT_REQUEST[..5]).unwrap()
        else {
            panic!("expected NeedMore");
        };
        // Garbage long enough to be a packet but without the head is an error.
        assert!(
            NiimbotDriver
                .parse_status(b"\x00\x01\x02\x03\x04\x05\x06\x07")
                .is_err()
        );
    }

    #[test]
    fn parse_probe_reads_identity_fields() {
        // Firmware reply: software version 5.22.
        let reply = packet::frame(0x49, &[5, 22]).unwrap();
        let identity = NiimbotDriver.parse_probe(&reply).unwrap();
        assert_eq!(identity.firmware.as_deref(), Some("5.22"));
        // The simulator's empty echo carries no identity.
        let reply = packet::frame(packet::GET_INFO, &[]).unwrap();
        assert!(NiimbotDriver.parse_probe(&reply).is_none());
        assert!(NiimbotDriver.parse_probe(b"garbage").is_none());
    }

    #[test]
    fn settings_commands_write_nothing() {
        let profile = profile_with(serde_json::json!({}));
        let options = resolved(&profile);
        let mut out = vec![1u8; 4];
        NiimbotDriver
            .settings_commands(&profile, &options, &mut out)
            .unwrap();
        assert_eq!(out, vec![1, 1, 1, 1], "settings are per-job, not persisted");
    }

    #[test]
    fn job_rejects_more_than_65535_copies() {
        let profile = profile_with(serde_json::json!({}));
        let setup = JobSetup {
            job: reyin_model::ids::JobId::new(),
            options: resolved(&profile),
            copies: 70_000,
            pages: Some(1),
            title: "t".into(),
        };
        assert!(NiimbotDriver.new_job(&profile, &setup).is_err());
    }

    #[test]
    fn capabilities_fallback_when_options_are_invalid() {
        // Capabilities must still be computable for a misconfigured profile.
        let profile = profile_with(serde_json::json!({"max_width_dots": "wide"}));
        let caps = NiimbotDriver.capabilities(&profile);
        assert_eq!(caps.max_width, Dots(96));
    }

    #[test]
    fn speed_range_passes_through() {
        let profile = profile_with(serde_json::json!({}));
        let caps = NiimbotDriver.capabilities(&profile);
        assert_eq!(
            caps.speed_ips_x10,
            IntRange {
                min: 20,
                max: 60,
                default: 40,
            }
        );
    }
}
