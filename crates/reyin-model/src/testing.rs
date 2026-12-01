//! Test doubles for other crates' tests (feature `testing`): a driver that writes a
//! readable trace instead of a printer language, and an in-memory transport.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use crate::capabilities::{Capabilities, Features, IntRange};
use crate::device::DeviceProfile;
use crate::document::Language;
use crate::driver::{Driver, Identity, JobEncoder, ProbeQuery, StatusParse, StatusQuery};
use crate::error::Error;
use crate::options::{LabelMode, MediaTracking, PrintMethod, ResolvedOptions};
use crate::raster::{JobSetup, PageSetup, RasterBand};
use crate::status::PrinterStatus;
use crate::transport::{LinkState, Transport, TransportError, TransportInfo};
use crate::units::{Dots, Um};

/// A driver that emits a line-based trace: `JOB`, `PAGE i WxL`, `BAND y rows`, `ENDPAGE i`,
/// `ENDJOB`, with every band's bytes appended in hex after `BAND`. Useful to test engines
/// without a real printer language.
#[derive(Debug, Default)]
pub struct NullDriver;

impl Driver for NullDriver {
    fn id(&self) -> &'static str {
        "null"
    }
    fn language(&self) -> Language {
        Language::Other("null".into())
    }

    fn capabilities(&self, profile: &DeviceProfile) -> Capabilities {
        Capabilities {
            resolutions: profile.media.resolutions.clone(),
            max_width: Dots(profile.media.max_width_dots),
            min_length: profile.media.min_length,
            max_length: profile.media.max_length,
            label_modes: if profile.label_modes.is_empty() {
                vec![LabelMode::TearOff]
            } else {
                profile.label_modes.clone()
            },
            media_tracking: vec![
                MediaTracking::Gap,
                MediaTracking::Mark,
                MediaTracking::Continuous,
            ],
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
            speed_ips_x10: profile.ranges.speed_ips_x10,
            tear_offset: profile.ranges.tear_offset_um,
            media_offset: profile.ranges.media_offset_um,
            rolls: profile.rolls.clone(),
            features: profile.features | Features::CONTINUOUS,
            bidirectional: true,
        }
    }

    fn new_job(
        &self,
        _profile: &DeviceProfile,
        setup: &JobSetup,
    ) -> Result<Box<dyn JobEncoder>, Error> {
        Ok(Box::new(NullEncoder {
            copies: setup.copies,
            labels: crate::driver::LabelCounter::new(1),
        }))
    }

    fn settings_commands(
        &self,
        _profile: &DeviceProfile,
        opts: &ResolvedOptions,
        out: &mut Vec<u8>,
    ) -> Result<(), Error> {
        out.extend_from_slice(
            format!(
                "SETTINGS darkness={} speed={}\n",
                opts.darkness_pct, opts.speed_ips_x10
            )
            .as_bytes(),
        );
        Ok(())
    }

    fn status_query(&self) -> Option<StatusQuery> {
        Some(StatusQuery {
            request: b"STATUS?\n",
            reply: crate::driver::ReplyFraming::Terminator(b"\n"),
            timeout_ms: 500,
        })
    }

    /// Replies `IDLE\n`, `BUSY\n` or `EMPTY\n`.
    fn parse_status(&self, reply: &[u8]) -> Result<StatusParse, Error> {
        if !reply.ends_with(b"\n") {
            return Ok(StatusParse::NeedMore);
        }
        let mut s = PrinterStatus::idle();
        match reply {
            b"IDLE\n" => {}
            b"BUSY\n" => s.state = crate::status::PrinterState::Processing,
            b"EMPTY\n" => {
                s.state = crate::status::PrinterState::Stopped;
                s.reasons.insert(crate::status::StateReason::MediaEmpty);
            }
            _ => {
                return Err(Error::new(
                    crate::error::ErrorCode::ETransportPipe,
                    "unexpected status reply",
                ));
            }
        }
        Ok(StatusParse::Complete(s))
    }

    fn probe(&self) -> Option<ProbeQuery> {
        None
    }
    fn parse_probe(&self, _reply: &[u8]) -> Option<Identity> {
        None
    }
    fn calibrate_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        out.extend_from_slice(b"CALIBRATE\n");
        Some(())
    }
    fn identify_commands(&self, _out: &mut Vec<u8>) -> Option<()> {
        None
    }
}

struct NullEncoder {
    copies: u32,
    labels: crate::driver::LabelCounter,
}

impl JobEncoder for NullEncoder {
    fn physical_labels(&self) -> crate::driver::PhysicalLabels {
        self.labels.total()
    }
    fn physical_labels_for(&self, pages: u32) -> crate::driver::PhysicalLabels {
        self.labels.labels_for(pages)
    }
    fn begin_job(&mut self, out: &mut Vec<u8>) -> Result<(), Error> {
        out.extend_from_slice(format!("JOB copies={}\n", self.copies).as_bytes());
        Ok(())
    }
    fn begin_page(&mut self, page: &PageSetup, out: &mut Vec<u8>) -> Result<(), Error> {
        self.labels.page();
        out.extend_from_slice(
            format!("PAGE {} {}x{}\n", page.index, page.width.0, page.length.0).as_bytes(),
        );
        Ok(())
    }
    fn band(&mut self, band: &RasterBand<'_>, out: &mut Vec<u8>) -> Result<(), Error> {
        band.validate()?;
        out.extend_from_slice(format!("BAND {} {} ", band.y, band.rows).as_bytes());
        for b in band.data {
            out.extend_from_slice(format!("{b:02x}").as_bytes());
        }
        out.push(b'\n');
        Ok(())
    }
    fn end_page(&mut self, page: &PageSetup, out: &mut Vec<u8>) -> Result<(), Error> {
        out.extend_from_slice(format!("ENDPAGE {}\n", page.index).as_bytes());
        Ok(())
    }
    fn end_job(&mut self, out: &mut Vec<u8>) -> Result<(), Error> {
        out.extend_from_slice(b"ENDJOB\n");
        Ok(())
    }
    fn raw(&mut self, data: &[u8], out: &mut Vec<u8>) -> Result<(), Error> {
        self.labels.raw();
        out.extend_from_slice(b"RAW ");
        out.extend_from_slice(data);
        out.push(b'\n');
        Ok(())
    }
}

/// An in-memory transport: records every write and returns scripted replies.
pub struct LoopbackTransport {
    info: TransportInfo,
    written: Mutex<Vec<u8>>,
    replies: Mutex<VecDeque<Vec<u8>>>,
    state: tokio::sync::watch::Sender<LinkState>,
    fail_next_write: Mutex<Option<TransportError>>,
}

impl LoopbackTransport {
    /// A new loopback for `info`.
    pub fn new(info: TransportInfo) -> Self {
        let (state, _) = tokio::sync::watch::channel(LinkState::Up);
        Self {
            info,
            written: Mutex::new(Vec::new()),
            replies: Mutex::new(VecDeque::new()),
            state,
            fail_next_write: Mutex::new(None),
        }
    }

    /// Queue a reply for the next `read`.
    pub fn push_reply(&self, reply: impl Into<Vec<u8>>) {
        lock(&self.replies).push_back(reply.into());
    }

    /// Everything written so far.
    pub fn written(&self) -> Vec<u8> {
        lock(&self.written).clone()
    }

    /// Make the next write fail with `err` (to test recovery paths).
    pub fn fail_next_write(&self, err: TransportError) {
        *lock(&self.fail_next_write) = Some(err);
    }

    /// Change the reported link state.
    pub fn set_link_state(&self, s: LinkState) {
        self.state.send_replace(s);
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[async_trait::async_trait]
impl Transport for LoopbackTransport {
    fn info(&self) -> &TransportInfo {
        &self.info
    }

    async fn write_all(&self, buf: &[u8]) -> Result<(), TransportError> {
        if let Some(e) = lock(&self.fail_next_write).take() {
            return Err(e);
        }
        if *self.state.borrow() == LinkState::Down {
            return Err(TransportError::Gone);
        }
        lock(&self.written).extend_from_slice(buf);
        Ok(())
    }

    async fn read(&self, buf: &mut [u8], _timeout: Duration) -> Result<usize, TransportError> {
        let mut q = lock(&self.replies);
        let Some(front) = q.front_mut() else {
            return Ok(0);
        };
        let n = front.len().min(buf.len());
        buf[..n].copy_from_slice(&front[..n]);
        front.drain(..n);
        if front.is_empty() {
            q.pop_front();
        }
        Ok(n)
    }

    async fn soft_reset(&self) -> Result<(), TransportError> {
        Ok(())
    }
    fn link_state(&self) -> tokio::sync::watch::Receiver<LinkState> {
        self.state.subscribe()
    }
    async fn close(&self) -> Result<(), TransportError> {
        self.state.send_replace(LinkState::Down);
        Ok(())
    }
}

/// A small device profile for tests (203 dpi, 4 in head).
pub fn test_profile() -> DeviceProfile {
    use crate::device::*;
    DeviceProfile {
        schema_version: 1,
        id: "test-203".into(),
        vendor: "Test".into(),
        model: "Null".into(),
        driver: "null".into(),
        driver_options: serde_json::json!({}),
        match_rules: MatchRules::default(),
        media: MediaLimits {
            resolutions: vec![crate::units::Dpi::square(203)],
            resolution_query: false,
            max_width_dots: 832,
            min_length: Um::from_mm(6),
            max_length: Um::from_mm(990),
            print_area_offset_dots: 0,
        },
        features: Features::GAP_SENSOR | Features::STATUS_QUERY,
        label_modes: vec![LabelMode::TearOff],
        print_methods: vec![PrintMethod::DirectThermal],
        rolls: vec![],
        ranges: Ranges {
            darkness: DarknessRange {
                min: 0,
                max: 100,
                default: 50,
                native_min: 0,
                native_max: 30,
            },
            speed_ips_x10: IntRange {
                min: 20,
                max: 60,
                default: 40,
            },
            tear_offset_um: Some(IntRange {
                min: -15_000,
                max: 15_000,
                default: 0,
            }),
            media_offset_um: Some(IntRange {
                min: -10_000,
                max: 10_000,
                default: 0,
            }),
        },
        transport: TransportTuning::default(),
        quirks: Quirks::default(),
    }
}
