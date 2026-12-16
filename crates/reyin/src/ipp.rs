//! IPP server wiring over reyin-core (enable the ipp-server feature).
#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use reyin_core::{
    Document, DocumentFormat, Job, JobOrigin, Manager, PrintOptions, Printer, PrinterState,
    PrinterStatus, SubmitRequest,
};
use reyin_ipp::attributes::{MediaFacts, PrinterFacts, Range};
use reyin_ipp::jobs::{JobInfo, JobSink, JobState, SubmitError, SubmittedDocument};
use reyin_ipp::server::{IppServerError, QueueSet, QueueSpec};
use reyin_model::capabilities::Capabilities;
use reyin_model::geometry::Rotation;
use reyin_model::media::MediaSize;
use reyin_model::options::{LabelMode, MediaTracking, Scaling};
use reyin_model::units::{Dpi, Um};
use uuid::Uuid;

pub use reyin_ipp::server::{
    AdminAuth, DnsSdMode, DnsSdRegistrar, IppConfig, IppServer, QueueInfo, RegistrationId, TlsMode,
};

const UUID_NAMESPACE: &str = "6f1b2d3e-6a4c-5b8e-9d2f-7a1c3e5b9d40";

/// The document formats this manager can actually process. PDF is listed (and
/// is the default format) only when the host turned PDF input on (SE-AR1);
/// otherwise IPP clients see raster formats only and send PWG or URF.
fn queue_formats(pdf_input: bool) -> Vec<String> {
    let mut formats: Vec<String> = Vec::new();
    if cfg!(feature = "formats") {
        formats.extend(
            ["image/png", "image/jpeg", "image/pwg-raster", "image/urf"]
                .into_iter()
                .map(str::to_string),
        );
    }
    if cfg!(feature = "pdf") && pdf_input {
        formats.insert(0, "application/pdf".to_string());
    }
    formats
}

/// Serve every printer known to the manager as an IPP queue.
pub async fn serve(manager: Manager, config: IppConfig) -> Result<IppServer, IppServerError> {
    let runtime = tokio::runtime::Handle::current();
    let formats = queue_formats(manager.pdf_input());
    let printers = manager.printers().await;
    let mut specs = Vec::new();
    let mut sinks: BTreeMap<String, Arc<dyn JobSink>> = BTreeMap::new();
    let mut used = BTreeSet::new();
    for info in printers {
        let printer = manager
            .printer(&info.id)
            .await
            .map_err(|_| IppServerError::Core)?;
        let slug = unique_slug(&info.id.0, &mut used);
        let capabilities = printer.capabilities().await.ok();
        let status = printer.status().await.ok();
        specs.push(spec_for(
            &info,
            &slug,
            capabilities.as_ref(),
            status.as_ref(),
            &config,
            &formats,
        ));
        sinks.insert(
            slug,
            Arc::new(CoreQueueSink::new(
                printer,
                runtime.clone(),
                formats.clone(),
            )) as Arc<dyn JobSink>,
        );
    }
    IppServer::start(Arc::new(CoreQueueSet { specs, sinks }), config).await
}

/// A queue set backed by the core manager.
pub struct CoreQueueSet {
    specs: Vec<QueueSpec>,
    sinks: BTreeMap<String, Arc<dyn JobSink>>,
}
impl QueueSet for CoreQueueSet {
    fn specs(&self) -> Vec<QueueSpec> {
        self.specs.clone()
    }
    fn sink(&self, slug: &str) -> Option<Arc<dyn JobSink>> {
        self.sinks.get(slug).cloned()
    }
}

fn unique_slug(id: &str, used: &mut BTreeSet<String>) -> String {
    let base: String = id
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let base = base.trim_matches('-').to_string();
    let base = if base.is_empty() {
        "printer".to_string()
    } else {
        base
    };
    let mut candidate = base.clone();
    let mut suffix = 2;
    while used.contains(&candidate) {
        candidate = format!("{base}-{suffix}");
        suffix += 1;
    }
    used.insert(candidate.clone());
    candidate
}

fn spec_for(
    info: &reyin_core::PrinterInfo,
    slug: &str,
    capabilities: Option<&Capabilities>,
    status: Option<&PrinterStatus>,
    config: &IppConfig,
    formats: &[String],
) -> QueueSpec {
    let uuid = Uuid::new_v5(
        &Uuid::parse_str(UUID_NAMESPACE).expect("fixed namespace"),
        info.id.0.as_bytes(),
    );
    let mut facts = facts_for(info, capabilities, status, config);
    facts.uuid = uuid.to_string();
    facts.formats = formats.to_vec();
    facts.default_format = formats
        .first()
        .cloned()
        .unwrap_or_else(|| "image/png".to_string());
    QueueSpec {
        id: info.id.0.clone(),
        slug: slug.to_string(),
        name: info.name.clone(),
        model: info.profile_id.clone(),
        formats: formats.to_vec(),
        uuid: uuid.to_string(),
        urf: "V1.4,W8,SRGB24".to_string(),
        facts,
    }
}

fn facts_for(
    info: &reyin_core::PrinterInfo,
    capabilities: Option<&Capabilities>,
    status: Option<&PrinterStatus>,
    config: &IppConfig,
) -> PrinterFacts {
    let mut facts = PrinterFacts {
        name: info.name.clone(),
        make_and_model: info.profile_id.clone(),
        ..PrinterFacts::default()
    };
    facts.info = format!("Reyin {} printer", facts.make_and_model);
    facts.more_info = None;
    facts.urf = "V1.4,W8,SRGB24".to_string();
    facts.icons = config.icon_png.is_some();
    if let Some(capabilities) = capabilities {
        facts.resolutions = capabilities
            .resolutions
            .iter()
            .map(|dpi| (dpi.x, dpi.y))
            .collect();
        facts.darkness = Some(Range {
            min: capabilities.darkness_pct.min,
            max: capabilities.darkness_pct.max,
            default: capabilities.darkness_pct.default,
        });
        facts.speed = Some(Range {
            min: capabilities.speed_ips_x10.min,
            max: capabilities.speed_ips_x10.max,
            default: capabilities.speed_ips_x10.default,
        });
        facts.label_modes = capabilities
            .label_modes
            .iter()
            .map(|mode| label_mode_keyword(*mode))
            .collect();
        facts.media_tracking = capabilities
            .media_tracking
            .iter()
            .map(|tracking| tracking_keyword(*tracking))
            .collect();
        if let Some(range) = capabilities.tear_offset {
            facts.tear_offset = Some(Range {
                min: range.min,
                max: range.max,
                default: range.default,
            });
        }
        if let Some(range) = capabilities.media_offset {
            facts.media_offset = Some(Range {
                min: range.min,
                max: range.max,
                default: range.default,
            });
        }
    }
    if let Some(status) = status {
        facts.state = match status.state {
            PrinterState::Idle => 3,
            PrinterState::Processing => 4,
            PrinterState::Stopped => 5,
        };
        let reasons: Vec<(String, String)> = status.reasons.iter().map(state_reason).collect();
        facts.state_reasons = reasons.iter().map(|(keyword, _)| keyword.clone()).collect();
        if let Some((_, message)) = reasons.first() {
            facts.state_message = Some(message.clone());
        }
        if let Some(media) = &status.media {
            let width_um = media.width.map(|width| width.0.max(0) as u64).unwrap_or(0);
            let length_um = media.length.map(|length| length.0.max(0) as u64);
            if width_um > 0 {
                facts.media = vec![MediaFacts {
                    pwg_name: media_name(width_um, length_um),
                    width_um,
                    length_um,
                    default: true,
                }];
            }
            if let Some(tracking) = media.tracking {
                facts.media_tracking = vec![tracking_keyword(tracking)];
            }
        }
    }
    facts
}

fn media_name(width_um: u64, length_um: Option<u64>) -> String {
    let width_mm = (width_um + 500) / 1000;
    match length_um {
        Some(length_um) => {
            let length_mm = (length_um + 500) / 1000;
            format!("custom_{width_mm}x{length_mm}mm_{width_mm}x{length_mm}mm")
        }
        None => format!("custom_{width_mm}x0mm_{width_mm}x0mm"),
    }
}

fn label_mode_keyword(mode: LabelMode) -> String {
    match mode {
        LabelMode::TearOff => "tear-off",
        LabelMode::PeelOff => "peel-off",
        LabelMode::Cutter => "cutter",
        LabelMode::CutterDelayed => "cutter-delayed",
        LabelMode::Rewind => "rewind",
        LabelMode::Applicator => "applicator",
        LabelMode::Kiosk => "kiosk",
    }
    .to_string()
}

fn tracking_keyword(tracking: MediaTracking) -> String {
    match tracking {
        MediaTracking::Gap => "web",
        MediaTracking::Mark => "mark",
        MediaTracking::Continuous => "continuous",
    }
    .to_string()
}

struct CachedJob {
    info: JobInfo,
    job: Option<Job>,
}

/// Refresh the cached job state after a core-confirmed transition, so
/// Get-Job-Attributes and the next hold/release pre-check see it.
fn set_cached_state(jobs: &Mutex<BTreeMap<u32, CachedJob>>, job_id: u32, state: JobState) {
    if let Some(cached) = jobs.lock().expect("job cache lock").get_mut(&job_id) {
        cached.info.state = state;
    }
}

/// The `job-state-reasons` keywords (RFC 8011 §5.3.8, PWG 5100.7) for a job
/// the core refused or failed, so a client can tell why it did not print.
fn failure_reasons(code: reyin_model::ErrorCode) -> Vec<String> {
    use reyin_model::ErrorCode as E;
    let reason = match code {
        E::EUnsupportedFormat | E::EInvalidDocument | E::EDocumentTooLarge => {
            "document-format-error"
        }
        E::EUnsupportedOption | E::EQrDoesNotFit | E::EQrVerifyFailed => {
            "document-unprintable-error"
        }
        E::EMediaEmpty => "resources-are-not-ready",
        E::ECoverOpen
        | E::ERibbonOut
        | E::EPrinterOffline
        | E::ETransportTimeout
        | E::ETransportGone
        | E::ETransportBusy
        | E::ETransportPipe => "printer-stopped",
        _ => "aborted-by-system",
    };
    vec![reason.to_string()]
}

/// Mark a cached job aborted and record why.
fn abort_cached(jobs: &Mutex<BTreeMap<u32, CachedJob>>, job_id: u32, code: reyin_model::ErrorCode) {
    if let Some(cached) = jobs.lock().expect("job cache lock").get_mut(&job_id) {
        cached.info.state = JobState::Aborted;
        cached.info.reasons = failure_reasons(code);
    }
}

/// A JobSink that submits documents to a core printer through a worker task.
pub struct CoreQueueSink {
    printer: Printer,
    runtime: tokio::runtime::Handle,
    jobs: Arc<Mutex<BTreeMap<u32, CachedJob>>>,
    commands: tokio::sync::mpsc::UnboundedSender<Command>,
    allowed_formats: Vec<String>,
}

enum Command {
    Cancel {
        job_id: u32,
    },
    Hold {
        job_id: u32,
        reply: tokio::sync::oneshot::Sender<Result<(), u16>>,
    },
    Release {
        job_id: u32,
        reply: tokio::sync::oneshot::Sender<Result<(), u16>>,
    },
    Identify,
}

impl CoreQueueSink {
    fn new(
        printer: Printer,
        runtime: tokio::runtime::Handle,
        allowed_formats: Vec<String>,
    ) -> Self {
        let jobs: Arc<Mutex<BTreeMap<u32, CachedJob>>> = Arc::new(Mutex::new(BTreeMap::new()));
        let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let worker_jobs = Arc::clone(&jobs);
        let worker_printer = printer.clone();
        runtime.spawn(async move {
            while let Some(command) = receiver.recv().await {
                match command {
                    Command::Identify => {
                        let _ = worker_printer.identify().await;
                    }
                    Command::Cancel { job_id } => {
                        let job = worker_jobs
                            .lock()
                            .expect("job cache lock")
                            .get(&job_id)
                            .and_then(|cached| cached.job.clone());
                        if let Some(job) = job {
                            let _ = job.cancel().await;
                        }
                    }
                    Command::Hold { job_id, reply } => {
                        let job = worker_jobs
                            .lock()
                            .expect("job cache lock")
                            .get(&job_id)
                            .and_then(|cached| cached.job.clone());
                        let result = match job {
                            Some(job) => match job.hold().await {
                                Ok(()) => {
                                    set_cached_state(&worker_jobs, job_id, JobState::Held);
                                    Ok(())
                                }
                                Err(error) => Err(ipp_status(&error)),
                            },
                            None => Err(0x0404),
                        };
                        let _ = reply.send(result);
                    }
                    Command::Release { job_id, reply } => {
                        let job = worker_jobs
                            .lock()
                            .expect("job cache lock")
                            .get(&job_id)
                            .and_then(|cached| cached.job.clone());
                        let result = match job {
                            Some(job) => match job.release().await {
                                Ok(()) => {
                                    set_cached_state(&worker_jobs, job_id, JobState::Pending);
                                    Ok(())
                                }
                                Err(error) => Err(ipp_status(&error)),
                            },
                            None => Err(0x0404),
                        };
                        let _ = reply.send(result);
                    }
                }
            }
        });
        Self {
            printer,
            runtime,
            jobs,
            commands,
            allowed_formats,
        }
    }
}

/// Map a core error to an IPP status: internal failures are a server error,
/// everything else is a client state error (the job cannot be held/released).
fn ipp_status(error: &reyin_core::Error) -> u16 {
    if error.code == reyin_model::ErrorCode::EInternal {
        tracing::warn!(error = %error.message, "hold/release failed internally");
        0x0500
    } else {
        0x0404
    }
}

impl CoreQueueSink {
    /// A hold/release is confirmed by the core before IPP reports success: the
    /// cached job may be absent until the submit task stores it, and the actor
    /// may reject the state change.
    fn command_with_reply(
        &self,
        job_id: u32,
        command: impl FnOnce(u32, tokio::sync::oneshot::Sender<Result<(), u16>>) -> Command,
    ) -> Result<(), SubmitError> {
        if !self
            .jobs
            .lock()
            .expect("job cache lock")
            .contains_key(&job_id)
        {
            return Err(SubmitError::NotFound);
        }
        // Check the runtime before sending: a current-thread runtime cannot be
        // blocked, so it must not enqueue an operation it cannot confirm (the
        // actor would still apply it while the client sees a failure).
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return Err(SubmitError::Busy);
        };
        if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::CurrentThread {
            return Err(SubmitError::Busy);
        }
        let (reply, receiver) = tokio::sync::oneshot::channel();
        if self.commands.send(command(job_id, reply)).is_err() {
            return Err(SubmitError::Rejected(0x0501));
        }
        // `block_in_place` moves the worker core aside so the actor task runs on
        // a replacement worker; even a 1-worker multi-thread runtime cannot
        // deadlock.
        match tokio::task::block_in_place(|| {
            handle.block_on(tokio::time::timeout(
                std::time::Duration::from_secs(2),
                receiver,
            ))
        }) {
            Ok(Ok(Ok(()))) => Ok(()),
            Ok(Ok(Err(status))) => Err(SubmitError::Rejected(status)),
            Ok(Err(_)) | Err(_) => Err(SubmitError::Busy),
        }
    }
}

impl JobSink for CoreQueueSink {
    fn submit(
        &self,
        document: SubmittedDocument,
        job_id: Option<u32>,
    ) -> Result<JobInfo, SubmitError> {
        let format = document
            .format
            .split(';')
            .next()
            .unwrap_or(&document.format)
            .trim()
            .to_ascii_lowercase();
        if !self
            .allowed_formats
            .iter()
            .any(|allowed| allowed == &format)
        {
            return Err(SubmitError::Rejected(0x040A));
        }
        let Some(format) = document_format(&format) else {
            return Err(SubmitError::Rejected(0x040A));
        };
        let job_id = job_id.ok_or(SubmitError::Busy)?;
        let quality = document.quality;
        let scaling = document.scaling.map(submitted_scaling);
        let mut options = submitted_options(document.copies, document.orientation, document.media);
        options.scaling = scaling;
        let mut submitted = SubmitRequest {
            document: Document::Bytes {
                format,
                data: document.bytes.into(),
            },
            options,
            title: document.name.clone(),
            origin: JobOrigin::Ipp {
                job_id: job_id as i32,
                user: document.user.clone(),
            },
            hold: false,
            reprint_safe: false,
            contains_secrets: false,
            render_time: None,
            untrusted_values: false,
            value_source: Default::default(),
        };
        let info = JobInfo {
            job_id,
            state: JobState::Pending,
            name: document.name,
            owner: document.user,
            reasons: Vec::new(),
        };
        self.jobs.lock().expect("job cache lock").insert(
            job_id,
            CachedJob {
                info: info.clone(),
                job: None,
            },
        );
        let printer = self.printer.clone();
        let jobs = Arc::clone(&self.jobs);
        self.runtime.spawn(async move {
            // RFC 8011 print-quality: draft is the lowest advertised resolution,
            // normal the advertised default, high the highest.
            if let Some(quality) = quality {
                match printer.capabilities().await {
                    Ok(capabilities) => {
                        submitted.options.resolution =
                            quality_resolution(quality, &capabilities.resolutions);
                    }
                    Err(error) => {
                        // Keep the core's default resolution rather than failing
                        // the submission over an advertisement query.
                        tracing::debug!(%error, "print-quality: capabilities unavailable");
                    }
                }
            }
            match printer.submit_with(submitted).await {
                Ok(job) => {
                    if let Some(cached) = jobs.lock().expect("job cache lock").get_mut(&job_id) {
                        cached.job = Some(job.clone());
                    }
                    let wait_jobs = Arc::clone(&jobs);
                    tokio::spawn(async move {
                        if let Ok(snapshot) = job.wait().await {
                            let state = map_state(snapshot.state);
                            if state == JobState::Aborted {
                                let code =
                                    snapshot.error.unwrap_or(reyin_model::ErrorCode::EInternal);
                                tracing::warn!(
                                    job_id,
                                    code = ?code,
                                    "ipp job aborted: the printer could not print it"
                                );
                                abort_cached(&wait_jobs, job_id, code);
                            } else if let Some(cached) =
                                wait_jobs.lock().expect("job cache lock").get_mut(&job_id)
                            {
                                cached.info.state = state;
                            }
                        }
                    });
                }
                Err(error) => {
                    tracing::warn!(
                        job_id,
                        code = ?error.code,
                        "ipp job refused: the core would not take it"
                    );
                    abort_cached(&jobs, job_id, error.code);
                }
            }
        });
        Ok(info)
    }

    fn cancel(&self, job_id: u32) -> Result<(), SubmitError> {
        if !self
            .jobs
            .lock()
            .expect("job cache lock")
            .contains_key(&job_id)
        {
            return Err(SubmitError::NotFound);
        }
        let _ = self.commands.send(Command::Cancel { job_id });
        Ok(())
    }

    fn hold(&self, job_id: u32) -> Result<(), SubmitError> {
        self.command_with_reply(job_id, |job_id, reply| Command::Hold { job_id, reply })
    }

    fn release(&self, job_id: u32) -> Result<(), SubmitError> {
        self.command_with_reply(job_id, |job_id, reply| Command::Release { job_id, reply })
    }

    fn info(&self, job_id: u32) -> Option<JobInfo> {
        self.jobs
            .lock()
            .expect("job cache lock")
            .get(&job_id)
            .map(|cached| cached.info.clone())
    }

    fn supports_hold_release(&self) -> bool {
        true
    }

    fn list(&self) -> Vec<JobInfo> {
        self.jobs
            .lock()
            .expect("job cache lock")
            .values()
            .map(|cached| cached.info.clone())
            .collect()
    }

    fn identify(&self) -> Result<(), SubmitError> {
        self.commands
            .send(Command::Identify)
            .map_err(|_| SubmitError::Busy)
    }
}

/// The IPP printer-state-reasons keyword and message for a core reason
/// (mapping table in docs/standards/ipp-everywhere.md).
fn state_reason(reason: &reyin_model::status::StateReason) -> (String, String) {
    use reyin_model::status::StateReason;
    let (keyword, message) = match reason {
        StateReason::MediaEmpty => ("media-empty-error", "Out of labels"),
        StateReason::MediaNeeded => ("media-needed-error", "Load labels"),
        StateReason::MediaJam => ("media-jam-error", "Label jam"),
        StateReason::MediaLow => ("media-low-warning", "Labels running low"),
        StateReason::CoverOpen => ("cover-open-error", "Print head open"),
        StateReason::MarkerSupplyEmpty => ("marker-supply-empty-error", "Ribbon out"),
        StateReason::MarkerSupplyLow => ("marker-supply-low-warning", "Ribbon low"),
        StateReason::Paused => ("paused", "Paused at the printer"),
        StateReason::Offline => ("offline-report", "Printer disconnected"),
        StateReason::HeadTooHot => ("other-warning", "Print head cooling"),
        StateReason::CutterError => ("other-error", "Cutter problem"),
        StateReason::MediaNotAuthorized => ("other-error", "Labels not accepted by this printer"),
        StateReason::Other(text) => ("other-report", text.as_str()),
        // StateReason is non_exhaustive: surface an unknown reason generically.
        _ => ("other-report", "unknown printer reason"),
    };
    (keyword.to_string(), message.to_string())
}

/// The resolution a print-quality value selects from the advertised list.
///
/// RFC 8011 §5.2.13: 3 draft, 4 normal, 5 high. Draft takes the lowest
/// advertised resolution, normal the advertised default (the first) and high
/// the highest.
fn quality_resolution(quality: u32, resolutions: &[Dpi]) -> Option<Dpi> {
    match quality {
        3 => resolutions.iter().min_by_key(|dpi| (dpi.x, dpi.y)).copied(),
        5 => resolutions.iter().max_by_key(|dpi| (dpi.x, dpi.y)).copied(),
        _ => resolutions.first().copied(),
    }
}

/// Map the IPP print scaling to the core's scaling mode.
fn submitted_scaling(scaling: reyin_ipp::jobs::PrintScaling) -> Scaling {
    match scaling {
        reyin_ipp::jobs::PrintScaling::Auto => Scaling::Auto,
        reyin_ipp::jobs::PrintScaling::Fit => Scaling::Fit,
        reyin_ipp::jobs::PrintScaling::Fill => Scaling::Fill,
        reyin_ipp::jobs::PrintScaling::None => Scaling::None,
    }
}

/// The core options a submitted document carries.
fn submitted_options(
    copies: Option<u32>,
    orientation: Option<u32>,
    media: Option<reyin_ipp::jobs::MediaStock>,
) -> PrintOptions {
    // RFC 8011 orientation-requested: 3 portrait, 4 landscape (+90 degrees
    // counterclockwise), 5 reverse-landscape (-90 degrees), 6 reverse-portrait.
    // `Rotation` is clockwise, so landscape is R270 and reverse-landscape R90.
    let orientation = orientation.and_then(|orientation| match orientation {
        3 => Some(Rotation::R0),
        4 => Some(Rotation::R270),
        5 => Some(Rotation::R90),
        6 => Some(Rotation::R180),
        _ => None,
    });
    // An unset media keeps the printer's current stock.
    let media_size = media.map(|stock| MediaSize {
        width: Um(i32::try_from(stock.width_um).unwrap_or(i32::MAX)),
        length: stock
            .length_um
            .map(|length| Um(i32::try_from(length).unwrap_or(i32::MAX))),
    });
    PrintOptions {
        copies,
        orientation,
        media_size,
        ..PrintOptions::default()
    }
}

fn document_format(format: &str) -> Option<DocumentFormat> {
    match format {
        "application/pdf" => Some(DocumentFormat::Pdf),
        "image/png" => Some(DocumentFormat::Png),
        "image/jpeg" => Some(DocumentFormat::Jpeg),
        "image/pwg-raster" => Some(DocumentFormat::PwgRaster),
        "image/urf" => Some(DocumentFormat::Urf),
        _ => None,
    }
}

fn map_state(state: reyin_core::JobState) -> JobState {
    match state {
        reyin_core::JobState::Pending => JobState::Pending,
        reyin_core::JobState::Processing => JobState::Processing,
        reyin_core::JobState::Paused | reyin_core::JobState::Reconnecting => JobState::Processing,
        reyin_core::JobState::Held => JobState::Held,
        reyin_core::JobState::Completed => JobState::Completed,
        reyin_core::JobState::Canceled => JobState::Canceled,
        reyin_core::JobState::Failed => JobState::Aborted,
        // JobState is non_exhaustive: an unknown state is reported as aborted.
        _ => JobState::Aborted,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn submitted_scaling_maps_every_mode() {
        use reyin_ipp::jobs::PrintScaling;
        assert_eq!(submitted_scaling(PrintScaling::Auto), Scaling::Auto);
        assert_eq!(submitted_scaling(PrintScaling::Fit), Scaling::Fit);
        assert_eq!(submitted_scaling(PrintScaling::Fill), Scaling::Fill);
        assert_eq!(submitted_scaling(PrintScaling::None), Scaling::None);
    }

    #[test]
    fn print_quality_selects_a_resolution() {
        // Equal-x non-square resolutions: the (x, y) order picks the smallest y
        // for the minimum and the largest for the maximum. An x-only order would
        // pick the first minimum and the last maximum (Rust's min/max tie rules),
        // which are the 203x406 and 300x300 entries here.
        let non_square = [
            Dpi { x: 203, y: 406 },
            Dpi { x: 203, y: 203 },
            Dpi { x: 300, y: 600 },
            Dpi { x: 300, y: 300 },
        ];
        assert_eq!(
            quality_resolution(3, &non_square),
            Some(Dpi { x: 203, y: 203 })
        );
        assert_eq!(
            quality_resolution(5, &non_square),
            Some(Dpi { x: 300, y: 600 })
        );
        let resolutions = [Dpi::square(203), Dpi::square(300)];
        assert_eq!(quality_resolution(3, &resolutions), Some(Dpi::square(203)));
        assert_eq!(quality_resolution(4, &resolutions), Some(Dpi::square(203)));
        assert_eq!(quality_resolution(5, &resolutions), Some(Dpi::square(300)));
        assert_eq!(quality_resolution(4, &[]), None);
    }

    #[test]
    fn submitted_options_carry_the_requested_copies() {
        assert_eq!(submitted_options(None, None, None).copies, None);
        assert_eq!(submitted_options(Some(2), None, None).copies, Some(2));
    }

    #[test]
    fn submitted_options_carry_the_requested_media() {
        let stock = reyin_ipp::jobs::MediaStock {
            width_um: 102_000,
            length_um: Some(152_000),
        };
        let options = submitted_options(None, None, Some(stock));
        assert_eq!(
            options.media_size,
            Some(MediaSize {
                width: Um(102_000),
                length: Some(Um(152_000)),
            })
        );
        assert_eq!(submitted_options(None, None, None).media_size, None);
    }

    #[test]
    fn submitted_options_map_the_requested_orientation() {
        use reyin_model::geometry::Rotation;
        assert_eq!(
            submitted_options(None, Some(3), None).orientation,
            Some(Rotation::R0)
        );
        assert_eq!(
            submitted_options(None, Some(4), None).orientation,
            Some(Rotation::R270),
            "landscape is +90 degrees counterclockwise and Rotation is clockwise"
        );
        assert_eq!(
            submitted_options(None, Some(5), None).orientation,
            Some(Rotation::R90)
        );
        assert_eq!(
            submitted_options(None, Some(6), None).orientation,
            Some(Rotation::R180)
        );
        assert_eq!(submitted_options(None, None, None).orientation, None);
    }

    #[test]
    fn formats_follow_the_build_features_and_the_pdf_input_setting() {
        let pdf = "application/pdf".to_string();
        let off = queue_formats(false);
        assert!(!off.contains(&pdf));
        assert!(off.contains(&"image/png".to_string()));
        let on = queue_formats(true);
        assert_eq!(on.first() == Some(&pdf), cfg!(feature = "pdf"));
    }

    #[test]
    fn state_reasons_follow_the_documented_table() {
        use reyin_model::status::StateReason;
        assert_eq!(
            state_reason(&StateReason::MediaEmpty).0,
            "media-empty-error"
        );
        assert_eq!(state_reason(&StateReason::HeadTooHot).0, "other-warning");
        assert_eq!(state_reason(&StateReason::CutterError).0, "other-error");
        assert_eq!(state_reason(&StateReason::Paused).0, "paused");
        assert_eq!(
            state_reason(&StateReason::Other("custom".into())).0,
            "other-report"
        );
        assert_eq!(state_reason(&StateReason::MediaEmpty).1, "Out of labels");
        assert_eq!(state_reason(&StateReason::CoverOpen).1, "Print head open");
    }

    #[test]
    fn media_tracking_uses_the_documented_keywords() {
        assert_eq!(tracking_keyword(MediaTracking::Gap), "web");
        assert_eq!(tracking_keyword(MediaTracking::Mark), "mark");
        assert_eq!(tracking_keyword(MediaTracking::Continuous), "continuous");
    }

    #[test]
    fn failure_reasons_name_why_a_job_did_not_print() {
        use reyin_model::ErrorCode as E;
        assert_eq!(
            failure_reasons(E::EUnsupportedFormat),
            ["document-format-error"]
        );
        assert_eq!(
            failure_reasons(E::EUnsupportedOption),
            ["document-unprintable-error"]
        );
        assert_eq!(failure_reasons(E::EMediaEmpty), ["resources-are-not-ready"]);
        assert_eq!(
            failure_reasons(E::EQrDoesNotFit),
            ["document-unprintable-error"]
        );
        assert_eq!(
            failure_reasons(E::EPermissionRequired),
            ["aborted-by-system"]
        );
        assert_eq!(failure_reasons(E::EPrinterOffline), ["printer-stopped"]);
        assert_eq!(failure_reasons(E::EInternal), ["aborted-by-system"]);
    }

    #[test]
    fn an_aborted_job_keeps_its_reason_in_the_cache() {
        let jobs = Mutex::new(BTreeMap::from([(
            3,
            CachedJob {
                info: JobInfo {
                    job_id: 3,
                    state: JobState::Pending,
                    name: String::new(),
                    owner: None,
                    reasons: Vec::new(),
                },
                job: None,
            },
        )]));
        abort_cached(&jobs, 3, reyin_model::ErrorCode::EInvalidDocument);
        let cache = jobs.lock().unwrap();
        let info = &cache[&3].info;
        assert_eq!(info.state, JobState::Aborted);
        assert_eq!(info.reasons, ["document-format-error"]);
    }

    #[test]
    fn hold_and_release_transitions_refresh_the_cached_state() {
        let jobs = Mutex::new(BTreeMap::from([(
            7,
            CachedJob {
                info: JobInfo {
                    job_id: 7,
                    state: JobState::Pending,
                    name: "fixture".into(),
                    owner: None,
                    reasons: Vec::new(),
                },
                job: None,
            },
        )]));
        set_cached_state(&jobs, 7, JobState::Held);
        assert_eq!(jobs.lock().unwrap()[&7].info.state, JobState::Held);
        set_cached_state(&jobs, 7, JobState::Pending);
        assert_eq!(jobs.lock().unwrap()[&7].info.state, JobState::Pending);
        // An unknown id is a no-op.
        set_cached_state(&jobs, 99, JobState::Held);
        assert!(!jobs.lock().unwrap().contains_key(&99));
    }
}
