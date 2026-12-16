//! Node.js binding for Reyin: the full Manager/Printer/Job API, live events,
//! QR fitting, label previews and typed error mapping.
//!
//! The JavaScript layer in `index.js` owns the public contract: it wraps these
//! native handles to add `AsyncIterable` event streams, `ReyinError` mapping and
//! the platform-package loader. Types are generated from the Rust declarations here
//! (`cargo`/`napi` d.ts snapshot) and from `schemas/` (`generated/schema-types.d.ts`).

#![deny(unsafe_code)]
#![allow(missing_docs)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use napi::bindgen_prelude::*;
use napi_derive::napi;
use reyin::capabilities::{Capabilities as CoreCapabilities, Features, IntRange};
use reyin::label::LabelDocument;
use reyin::media::MediaProfile;
use reyin::options::{LabelMode, MediaTracking, PrintMethod, PrintOptions, Roll};
use reyin::status::{LoadedMedia, PrinterStatus};
use reyin::transport::TransportKind;
use reyin::units::{Dots, Dpi, Um};
use reyin::{
    Document, DocumentFormat, Event, JobInfo, JobOrigin, Language, Manager as CoreManager,
    Printer as CorePrinter, PrinterId, Rotation, SubmitRequest,
};
use tokio::sync::Mutex as AsyncMutex;
use tokio::sync::Notify;
use tokio::sync::broadcast;

/// Field separator for the machine-readable error prefix (unit separator).
const ERROR_SEP: char = '\u{1f}';

/// How long close() waits for in-flight operations before reporting a typed
/// timeout; shutdown keeps running in the background after that.
const CLOSE_WAIT: Duration = Duration::from_secs(5);

/// Binding version.
#[napi]
pub fn version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

fn node_error(code: &str, retryable: bool, message: impl AsRef<str>) -> Error {
    Error::from_reason(format!(
        "{code}{sep}{retryable}{sep}{}",
        message.as_ref(),
        sep = ERROR_SEP
    ))
}

/// Map a core error to the binding error format; `index.js` turns it into a
/// `ReyinError` with `code` and `retryable`.
fn core_error(error: reyin::Error) -> Error {
    node_error(error.code.as_str(), error.retryable, error.message)
}

fn invalid_document(message: impl AsRef<str>) -> Error {
    node_error("E_INVALID_DOCUMENT", false, message)
}

fn unsupported(message: impl AsRef<str>) -> Error {
    node_error("E_UNSUPPORTED_OPTION", false, message)
}

fn internal(message: impl AsRef<str>) -> Error {
    node_error("E_INTERNAL", false, message)
}

fn json_str<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(ToOwned::to_owned))
        .unwrap_or_default()
}

fn rfc3339(value: time::OffsetDateTime) -> String {
    value
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

fn transport_kind_name(kind: TransportKind) -> String {
    json_str(&kind)
}

/// Manager creation options. The native layer validates shapes; `index.js`
/// validates user-facing option combinations before calling in.
#[napi(object)]
pub struct ManagerOptions {
    /// Directory for the journal and spool.
    pub data_dir: String,
    /// Transport kinds to register (all enabled kinds when omitted).
    pub transport_kinds: Option<Vec<String>>,
    /// Test/CI convenience: an in-process ZPL simulator instead of real transports.
    pub simulator: Option<bool>,
    /// Accept PDF documents (default false: PDF is parsed in this process with
    /// no sandbox: a known limitation).
    pub pdf_input: Option<bool>,
}

/// A discovered or journaled printer.
#[napi(object)]
#[derive(Clone)]
pub struct PrinterInfo {
    /// Stable id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Device profile id.
    pub profile: String,
    /// Last known address, `kind:address`.
    pub address: String,
    /// Last known transport kind.
    pub transport: String,
    /// Last known state (`idle`, `processing` or `stopped`).
    pub state: String,
    /// Identification failed; the user must pick a profile.
    pub needs_setup: bool,
    /// When the device was last seen (RFC 3339), if known.
    pub last_seen: Option<String>,
}

fn printer_info(info: reyin::PrinterInfo) -> PrinterInfo {
    PrinterInfo {
        id: info.id.to_string(),
        name: info.name,
        profile: info.profile_id,
        address: format!(
            "{}:{}",
            transport_kind_name(info.address.kind),
            info.address.address
        ),
        transport: transport_kind_name(info.address.kind),
        state: json_str(&info.state),
        needs_setup: info.needs_setup,
        last_seen: info.last_seen.map(rfc3339),
    }
}

/// An inclusive integer range with its default.
#[napi(object)]
#[derive(Clone)]
pub struct IntRangeInfo {
    /// Smallest allowed value.
    pub min: i32,
    /// Largest allowed value.
    pub max: i32,
    /// Default value.
    pub default: i32,
}

fn int_range(range: IntRange) -> IntRangeInfo {
    IntRangeInfo {
        min: range.min,
        max: range.max,
        default: range.default,
    }
}

/// A resolution in dots per inch.
#[napi(object)]
#[derive(Clone)]
pub struct DpiInfo {
    /// Horizontal resolution.
    pub x: u16,
    /// Vertical resolution.
    pub y: u16,
}

/// What a printer can do.
#[napi(object)]
#[derive(Clone)]
pub struct Capabilities {
    /// Supported resolutions; the first is the default.
    pub resolutions: Vec<DpiInfo>,
    /// Print head width in dots.
    pub max_width_dots: u32,
    /// Shortest printable label, micrometres.
    pub min_length_um: i32,
    /// Longest printable label, micrometres.
    pub max_length_um: i32,
    /// Supported label modes.
    pub label_modes: Vec<String>,
    /// Supported media tracking.
    pub media_tracking: Vec<String>,
    /// Supported print methods.
    pub print_methods: Vec<String>,
    /// Darkness range in percent.
    pub darkness_pct: IntRangeInfo,
    /// Speed range in tenths of an inch per second.
    pub speed_ips_x10: IntRangeInfo,
    /// Tear-off offset range, if adjustable.
    pub tear_offset_um: Option<IntRangeInfo>,
    /// Media offset range, if adjustable.
    pub media_offset_um: Option<IntRangeInfo>,
    /// Selectable rolls.
    pub rolls: Vec<serde_json::Value>,
    /// Hardware features, as snake_case names.
    pub features: Vec<String>,
    /// Whether the link can carry replies from the printer.
    pub bidirectional: bool,
}

fn capabilities(caps: CoreCapabilities) -> Capabilities {
    Capabilities {
        resolutions: caps
            .resolutions
            .into_iter()
            .map(|dpi| DpiInfo { x: dpi.x, y: dpi.y })
            .collect(),
        max_width_dots: caps.max_width.0,
        min_length_um: caps.min_length.0,
        max_length_um: caps.max_length.0,
        label_modes: caps.label_modes.iter().map(json_str).collect(),
        media_tracking: caps.media_tracking.iter().map(json_str).collect(),
        print_methods: caps.print_methods.iter().map(json_str).collect(),
        darkness_pct: int_range(caps.darkness_pct),
        speed_ips_x10: int_range(caps.speed_ips_x10),
        tear_offset_um: caps.tear_offset.map(int_range),
        media_offset_um: caps.media_offset.map(int_range),
        rolls: caps
            .rolls
            .iter()
            .filter_map(|roll| serde_json::to_value(roll).ok())
            .collect(),
        features: caps
            .features
            .names()
            .into_iter()
            .map(str::to_owned)
            .collect(),
        bidirectional: caps.bidirectional,
    }
}

/// Media the printer reports as loaded.
#[napi(object)]
#[derive(Clone)]
pub struct LoadedMediaInfo {
    /// Label width, micrometres.
    pub width_um: Option<i32>,
    /// Label length, micrometres; absent for continuous media.
    pub length_um: Option<i32>,
    /// Kind of media.
    pub kind: Option<String>,
    /// Tracking in use.
    pub tracking: Option<String>,
    /// Vendor code reported by the printer.
    pub vendor_code: Option<String>,
}

fn loaded_media(media: LoadedMedia) -> LoadedMediaInfo {
    LoadedMediaInfo {
        width_um: media.width.map(|width| width.0),
        length_um: media.length.map(|length| length.0),
        kind: media.kind.as_ref().map(json_str),
        tracking: media.tracking.as_ref().map(json_str),
        vendor_code: media.vendor_code,
    }
}

/// A printer status snapshot.
#[napi(object)]
#[derive(Clone)]
pub struct StatusInfo {
    /// Overall state (`idle`, `processing` or `stopped`).
    pub state: String,
    /// IPP state-reason keywords, ordered.
    pub reasons: Vec<String>,
    /// What the printer reports loaded, if it can tell.
    pub media: Option<LoadedMediaInfo>,
    /// Odometer, if reported.
    pub labels_printed: Option<i64>,
    /// Labels still to print in the current batch, if reported.
    pub batch_remaining: Option<u32>,
    /// This reply announces a finished page.
    pub page_completed: bool,
}

/// JSON shape of a printer status, matching the public `PrinterStatus` type.
/// Used both for direct status() results and for `printer-status` events; the
/// diagnostic raw bytes are intentionally not exposed.
fn status_value(status: &PrinterStatus) -> serde_json::Value {
    let media = status.media.as_ref().map(|media| {
        serde_json::json!({
            "widthUm": media.width.map(|width| width.0),
            "lengthUm": media.length.map(|length| length.0),
            "kind": media.kind.as_ref().map(json_str),
            "tracking": media.tracking.as_ref().map(json_str),
            "vendorCode": media.vendor_code,
        })
    });
    serde_json::json!({
        "state": json_str(&status.state),
        "reasons": status.reasons.iter().map(json_str).collect::<Vec<_>>(),
        "media": media,
        "labelsPrinted": status
            .labels_printed
            .and_then(|labels| i64::try_from(labels).ok()),
        "batchRemaining": status.batch_remaining,
        "pageCompleted": status.page_completed,
    })
}

fn printer_status(status: PrinterStatus) -> StatusInfo {
    StatusInfo {
        state: json_str(&status.state),
        reasons: status.reasons.iter().map(json_str).collect(),
        media: status.media.map(loaded_media),
        labels_printed: status
            .labels_printed
            .and_then(|labels| i64::try_from(labels).ok()),
        batch_remaining: status.batch_remaining,
        page_completed: status.page_completed,
    }
}

/// A job's public snapshot.
#[napi(object)]
#[derive(Clone)]
pub struct JobInfoNode {
    /// Job id.
    pub id: String,
    /// Owning printer.
    pub printer: String,
    /// Current state.
    pub state: String,
    /// Why the job is paused, if it is.
    pub pause_reason: Option<serde_json::Value>,
    /// Human-readable title.
    pub title: String,
    /// Where the job came from.
    pub origin: serde_json::Value,
    /// Total labels, if known.
    pub labels_total: Option<u32>,
    /// Labels written to the printer.
    pub labels_sent: u32,
    /// Labels confirmed printed.
    pub labels_confirmed: u32,
    /// Stable error code, if the job failed.
    pub error: Option<String>,
    /// Creation time (RFC 3339).
    pub created: String,
    /// Last update (RFC 3339).
    pub updated: String,
}

fn job_info(info: JobInfo) -> JobInfoNode {
    JobInfoNode {
        id: info.id.to_string(),
        printer: info.printer.to_string(),
        state: json_str(&info.state),
        pause_reason: info
            .pause_reason
            .as_ref()
            .and_then(|reason| serde_json::to_value(reason).ok()),
        title: info.title,
        origin: serde_json::to_value(&info.origin).unwrap_or(serde_json::Value::Null),
        labels_total: info.labels_total,
        labels_sent: info.labels_sent,
        labels_confirmed: info.labels_confirmed,
        error: info.error.map(|code| code.as_str().to_string()),
        created: rfc3339(info.created),
        updated: rfc3339(info.updated),
    }
}

/// One job submission.
#[napi(object)]
pub struct DocumentInput {
    /// Path to a document on disk (format detected from content when omitted).
    pub path: Option<String>,
    /// In-memory document bytes.
    pub bytes: Option<Buffer>,
    /// Format of `bytes` (or of `path`, to skip detection).
    pub format: Option<serde_json::Value>,
    /// A label document with data-merge records.
    pub label: Option<serde_json::Value>,
    /// One record per label for a label document; none means one label.
    pub data: Option<Vec<serde_json::Value>>,
}

fn parse_document_format(value: serde_json::Value) -> Result<DocumentFormat> {
    serde_json::from_value(value).map_err(|error| {
        node_error(
            "E_UNSUPPORTED_FORMAT",
            false,
            format!("invalid document format: {error}"),
        )
    })
}

fn parse_document(input: DocumentInput) -> Result<Document> {
    let variants = usize::from(input.path.is_some())
        + usize::from(input.bytes.is_some())
        + usize::from(input.label.is_some());
    if variants != 1 {
        return Err(unsupported(
            "document must set exactly one of path, bytes or label",
        ));
    }
    if let Some(path) = input.path {
        let format = input.format.map(parse_document_format).transpose()?;
        return Ok(Document::File {
            format,
            path: PathBuf::from(path),
        });
    }
    if let Some(bytes) = input.bytes {
        let format = input
            .format
            .ok_or_else(|| invalid_document("bytes documents require a format"))?;
        return Ok(Document::Bytes {
            format: parse_document_format(format)?,
            data: bytes.to_vec().into(),
        });
    }
    let label = input
        .label
        .ok_or_else(|| invalid_document("label document is missing"))?;
    let doc = LabelDocument::from_json_value(label)
        .map_err(|error| invalid_document(format!("invalid label document: {error}")))?;
    let problems = doc.validate();
    if !problems.is_empty() {
        return Err(invalid_document(problems.join("; ")));
    }
    let data = input
        .data
        .unwrap_or_default()
        .into_iter()
        .map(|record| match record {
            serde_json::Value::Object(record) => Ok(record),
            _ => Err(invalid_document("label data records must be JSON objects")),
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Document::Label {
        doc: Box::new(doc),
        data,
    })
}

fn parse_print_options(options: Option<serde_json::Value>) -> Result<PrintOptions> {
    match options {
        Some(value) => serde_json::from_value(value)
            .map_err(|error| unsupported(format!("invalid print options: {error}"))),
        None => Ok(PrintOptions::default()),
    }
}

/// Shared manager state. Printer and job handles keep this alive, but only the
/// manager owns the core engine: close() takes it out, so child handles fail with
/// E_CLOSED instead of resurrecting actors after shutdown.
struct ManagerState {
    core: Mutex<Option<Arc<CoreManager>>>,
    closed: AtomicBool,
    closed_wake: Notify,
    shutdown_complete: AtomicBool,
    shutdown_wake: Notify,
}

impl ManagerState {
    fn new(core: CoreManager) -> Self {
        Self {
            core: Mutex::new(Some(Arc::new(core))),
            closed: AtomicBool::new(false),
            closed_wake: Notify::new(),
            shutdown_complete: AtomicBool::new(false),
            shutdown_wake: Notify::new(),
        }
    }

    fn core(&self) -> Result<Arc<CoreManager>> {
        self.core
            .lock()
            .expect("manager lock")
            .clone()
            .ok_or_else(|| node_error("E_CLOSED", false, "manager is closed"))
    }

    fn mark_closed(&self) {
        self.closed.store(true, Ordering::Release);
        self.closed_wake.notify_waiters();
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Resolve once the manager starts closing; registers before re-checking so
    /// a close between the check and the await is not lost.
    async fn wait_closed(&self) {
        if self.is_closed() {
            return;
        }
        let notified = self.closed_wake.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.is_closed() {
            return;
        }
        notified.await;
    }

    fn mark_shutdown_complete(&self) {
        self.shutdown_complete.store(true, Ordering::Release);
        self.shutdown_wake.notify_waiters();
    }

    /// Wait for the shutdown task a concurrent close() started. Used so a second
    /// close reports only after the engine is really gone.
    async fn wait_shutdown_complete(&self) {
        if self.shutdown_complete.load(Ordering::Acquire) {
            return;
        }
        let notified = self.shutdown_wake.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.shutdown_complete.load(Ordering::Acquire) {
            return;
        }
        notified.await;
    }
}

/// Why a close() call did not complete synchronously.
enum CloseError {
    /// Another close already completed.
    AlreadyClosed,
    /// In-flight operations held the engine past the wait budget; shutdown is
    /// still running in the background.
    Timeout,
    /// The core shutdown returned an error.
    Shutdown(reyin::Error),
    /// The shutdown task itself failed (panic/abort or join error).
    Internal(String),
}

/// Shared close implementation; wait bounds how long the caller waits for
/// in-flight engine clones (tests use a small budget, the binding uses
/// CLOSE_WAIT). The shutdown task is detached on timeout so it still completes.
async fn close_manager(
    state: Arc<ManagerState>,
    wait: Duration,
) -> std::result::Result<(), CloseError> {
    let manager = {
        let mut guard = state.core.lock().expect("manager lock");
        guard.take()
    };
    let Some(manager) = manager else {
        return match tokio::time::timeout(wait, state.wait_shutdown_complete()).await {
            Ok(()) => Err(CloseError::AlreadyClosed),
            Err(_) => Err(CloseError::Timeout),
        };
    };
    // End live event streams now, even though the core keeps its discovery
    // tasks (and therefore the bus sender) alive.
    state.mark_closed();
    let background = Arc::clone(&state);
    let task = tokio::spawn(async move {
        let mut manager = manager;
        let result = loop {
            match Arc::try_unwrap(manager) {
                Ok(core) => break core.shutdown().await,
                Err(arc) => {
                    manager = arc;
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            }
        };
        background.mark_shutdown_complete();
        result
    });
    match tokio::time::timeout(wait, task).await {
        Ok(Ok(result)) => result.map_err(CloseError::Shutdown),
        Ok(Err(join)) => {
            state.mark_shutdown_complete();
            Err(CloseError::Internal(format!(
                "shutdown task failed: {join}"
            )))
        }
        Err(_) => Err(CloseError::Timeout),
    }
}

/// A manager handle.
#[napi]
pub struct Manager {
    state: Arc<ManagerState>,
}

#[napi]
impl Manager {
    /// Create a manager and start its discovery task.
    #[napi(factory)]
    pub async fn create(options: ManagerOptions) -> Result<Manager> {
        let simulator = options.simulator.unwrap_or(false);
        if simulator && options.transport_kinds.is_some() {
            return Err(unsupported(
                "simulator cannot be combined with transportKinds",
            ));
        }
        let mut builder = CoreManager::builder().data_dir(&options.data_dir);
        if simulator {
            let provider = reyin::sim::SimProvider::new();
            provider.add(reyin::sim::SimDevice::new(
                reyin::sim::Emulator::Zpl,
                "zebra-zd421-203",
                "node-sim",
            ));
            // Short poll interval so simulator tests observe printer-status
            // events quickly; this is part of the test convenience, not the
            // production transports contract.
            builder = builder
                .driver(Arc::new(reyin_driver_zpl::ZplDriver))
                .transport(Arc::new(provider))
                .poll_intervals(Duration::from_millis(250), Duration::from_millis(250));
        } else {
            let wanted = options
                .transport_kinds
                .as_ref()
                .map(|kinds| {
                    kinds
                        .iter()
                        .map(|kind| {
                            serde_json::from_value::<TransportKind>(
                                serde_json::Value::String(kind.clone()),
                            )
                            .map_err(|_| {
                                unsupported(format!(
                                    "unknown transport kind `{kind}`; expected usb, bt-classic, ble, tcp or sim"
                                ))
                            })
                        })
                        .collect::<Result<Vec<_>>>()
                })
                .transpose()?;
            for driver in reyin::Drivers::all() {
                builder = builder.driver(driver);
            }
            for provider in reyin::Transports::all() {
                if wanted
                    .as_ref()
                    .is_none_or(|kinds| kinds.contains(&provider.kind()))
                {
                    builder = builder.transport(provider);
                }
            }
        }
        // PDF input is off unless the caller sets pdfInput, because the renderer has no
        // sandbox; then macOS/iOS use the system CoreGraphics backend and other
        // platforms hayro, both in this process.
        if options.pdf_input.unwrap_or(false) {
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            let backend = Arc::new(reyin::pdf::apple::AppleBackend);
            #[cfg(not(any(target_os = "macos", target_os = "ios")))]
            let backend = Arc::new(reyin::pdf::hayro::HayroBackend);
            builder = builder.pdf_backend(backend);
        }
        let manager = builder.build().await.map_err(core_error)?;
        Ok(Manager {
            state: Arc::new(ManagerState::new(manager)),
        })
    }

    /// Discover printers once.
    #[napi]
    pub async fn discover(&self, timeout_ms: u32) -> Result<Vec<PrinterInfo>> {
        let printers = self
            .state
            .core()?
            .discover(Duration::from_millis(u64::from(timeout_ms)))
            .await
            .map_err(core_error)?;
        Ok(printers.into_iter().map(printer_info).collect())
    }

    /// A printer handle, connecting on demand.
    #[napi]
    pub async fn printer(&self, id: String) -> Result<Printer> {
        let manager = self.state.core()?;
        let info = manager
            .printers()
            .await
            .into_iter()
            .find(|printer| printer.id.to_string() == id)
            .ok_or_else(|| {
                node_error(
                    "E_PRINTER_NOT_FOUND",
                    false,
                    format!("no such printer: {id}"),
                )
            })?;
        let handle: CorePrinter = manager.printer(&info.id).await.map_err(core_error)?;
        let caps = handle.capabilities().await.map_err(core_error)?;
        Ok(Printer {
            state: Arc::clone(&self.state),
            info: printer_info(info),
            capabilities: capabilities(caps),
        })
    }

    /// Subscribe to engine events.
    #[napi]
    pub fn events(&self) -> Result<EventQueue> {
        let receiver = self.state.core()?.events();
        Ok(EventQueue::new(
            receiver,
            None,
            Some(Arc::clone(&self.state)),
        ))
    }

    /// Shut the engine down. Printer and job handles reject with E_CLOSED
    /// afterwards. A second close waits for the shutdown already in progress and
    /// then rejects with E_CLOSED. The call waits up to five seconds for
    /// in-flight operations; on timeout it rejects with E_INTERNAL while
    /// shutdown continues in the background.
    #[napi]
    pub async fn close(&self) -> Result<()> {
        match close_manager(Arc::clone(&self.state), CLOSE_WAIT).await {
            Ok(()) => Ok(()),
            Err(CloseError::AlreadyClosed) => {
                Err(node_error("E_CLOSED", false, "manager is already closed"))
            }
            Err(CloseError::Timeout) => Err(node_error(
                "E_INTERNAL",
                false,
                "shutdown is still waiting for an in-flight operation; it continues in the background",
            )),
            Err(CloseError::Shutdown(error)) => Err(core_error(error)),
            Err(CloseError::Internal(message)) => Err(internal(message)),
        }
    }
}

/// A printer handle.
#[napi]
pub struct Printer {
    state: Arc<ManagerState>,
    info: PrinterInfo,
    capabilities: Capabilities,
}

#[napi]
impl Printer {
    /// The stable printer id.
    #[napi(getter)]
    pub fn id(&self) -> String {
        self.info.id.clone()
    }

    /// The printer snapshot taken when the handle was created.
    #[napi(getter)]
    pub fn info(&self) -> PrinterInfo {
        self.info.clone()
    }

    /// What this printer can do.
    #[napi]
    pub fn capabilities(&self) -> Capabilities {
        self.capabilities.clone()
    }

    /// Live status, or the last known one if the link is down.
    #[napi]
    pub async fn status(&self) -> Result<StatusInfo> {
        let printer = self
            .state
            .core()?
            .printer(&PrinterId(self.info.id.clone()))
            .await
            .map_err(core_error)?;
        printer
            .status()
            .await
            .map(printer_status)
            .map_err(core_error)
    }

    /// Submit a document.
    #[napi]
    pub async fn submit(
        &self,
        document: DocumentInput,
        options: Option<serde_json::Value>,
    ) -> Result<JobHandle> {
        let document = parse_document(document)?;
        let options = parse_print_options(options)?;
        let printer = self
            .state
            .core()?
            .printer(&PrinterId(self.info.id.clone()))
            .await
            .map_err(core_error)?;
        let job = printer
            .submit_with(SubmitRequest {
                document,
                options,
                title: String::new(),
                origin: JobOrigin::Api,
                hold: false,
                reprint_safe: false,
                contains_secrets: false,
                render_time: None,
                untrusted_values: false,
                value_source: Default::default(),
            })
            .await
            .map_err(core_error)?;
        Ok(JobHandle {
            state: Arc::clone(&self.state),
            id: job.id(),
        })
    }
}

/// A submitted job.
#[napi]
pub struct JobHandle {
    state: Arc<ManagerState>,
    id: reyin::JobId,
}

#[napi]
impl JobHandle {
    /// The job id.
    #[napi(getter)]
    pub fn id(&self) -> String {
        self.id.to_string()
    }

    /// The current snapshot.
    #[napi]
    pub async fn info(&self) -> Result<JobInfoNode> {
        let job = self.state.core()?.job(&self.id).await.map_err(core_error)?;
        job.info().await.map(job_info).map_err(core_error)
    }

    /// Wait until the job reaches a terminal state.
    #[napi]
    pub async fn wait(&self) -> Result<JobInfoNode> {
        let job = self.state.core()?.job(&self.id).await.map_err(core_error)?;
        job.wait().await.map(job_info).map_err(core_error)
    }

    /// Cancel the job.
    #[napi]
    pub async fn cancel(&self) -> Result<()> {
        let job = self.state.core()?.job(&self.id).await.map_err(core_error)?;
        job.cancel().await.map_err(core_error)
    }

    /// Events for this job only. The stream ends after the job reaches a terminal
    /// state; subscribing after that yields a stream that is already finished.
    #[napi]
    pub fn events(&self) -> Result<EventQueue> {
        Ok(EventQueue::new(
            self.state.core()?.events(),
            Some(self.id),
            Some(Arc::clone(&self.state)),
        ))
    }
}

/// A bounded live event stream. The JavaScript wrapper turns this into an
/// `AsyncIterable`; `next()` resolves `null` once the stream ends.
#[napi]
pub struct EventQueue {
    inner: Arc<EventQueueInner>,
}

struct EventQueueInner {
    receiver: AsyncMutex<Option<broadcast::Receiver<Event>>>,
    closed: AtomicBool,
    wake: Notify,
    job: Option<reyin::JobId>,
    state: Option<Arc<ManagerState>>,
}

impl EventQueue {
    fn new(
        receiver: broadcast::Receiver<Event>,
        job: Option<reyin::JobId>,
        state: Option<Arc<ManagerState>>,
    ) -> Self {
        Self {
            inner: Arc::new(EventQueueInner {
                receiver: AsyncMutex::new(Some(receiver)),
                closed: AtomicBool::new(false),
                wake: Notify::new(),
                job,
                state,
            }),
        }
    }
}

#[napi]
impl EventQueue {
    /// The next event, or `null` when the stream is finished.
    #[napi]
    pub async fn next(&self) -> Result<Option<serde_json::Value>> {
        self.next_event().await.map_err(internal)
    }

    /// End the stream. A pending `next()` resolves `null`.
    #[napi]
    pub fn close(&self) {
        self.inner.closed.store(true, Ordering::Release);
        self.inner.wake.notify_waiters();
    }
}

impl EventQueue {
    /// Testable core of `next()`; string errors keep it out of the napi layer.
    async fn next_event(&self) -> std::result::Result<Option<serde_json::Value>, String> {
        let mut guard = self.inner.receiver.lock().await;
        let Some(receiver) = guard.as_mut() else {
            return Ok(None);
        };
        loop {
            if self.inner.closed.load(Ordering::Acquire) {
                return Ok(None);
            }
            // Drain buffered events first, so a stream created before a burst of
            // events still delivers them.
            match receiver.try_recv() {
                Ok(event) => {
                    if let Some(value) = accept_event(&self.inner, event)? {
                        return Ok(Some(value));
                    }
                    continue;
                }
                Err(broadcast::error::TryRecvError::Lagged(_)) => continue,
                Err(broadcast::error::TryRecvError::Empty) => {}
                Err(broadcast::error::TryRecvError::Closed) => {
                    self.inner.closed.store(true, Ordering::Release);
                    return Ok(None);
                }
            }
            // A job stream ends when its job is terminal, so `for await` always
            // terminates even if the job finished before the subscription.
            if let (Some(state), Some(job)) = (&self.inner.state, self.inner.job) {
                let terminal = match state.core() {
                    Ok(core) => match core.job(&job).await {
                        Ok(handle) => handle
                            .info()
                            .await
                            .map(|info| info.state.is_terminal())
                            .unwrap_or(true),
                        Err(_) => true,
                    },
                    Err(_) => true,
                };
                if terminal {
                    // The journal can flip to a terminal state just before the
                    // actor publishes the terminal event; give the in-flight
                    // event a short bounded grace period so subscribers that
                    // started before the job ended still see it.
                    let deadline = tokio::time::Instant::now() + Duration::from_millis(25);
                    loop {
                        let remaining =
                            deadline.saturating_duration_since(tokio::time::Instant::now());
                        if remaining.is_zero() {
                            self.inner.closed.store(true, Ordering::Release);
                            return Ok(None);
                        }
                        match tokio::time::timeout(remaining, receiver.recv()).await {
                            Ok(Ok(event)) => {
                                if let Some(value) = accept_event(&self.inner, event)? {
                                    return Ok(Some(value));
                                }
                            }
                            Ok(Err(broadcast::error::RecvError::Lagged(_))) => {}
                            Ok(Err(broadcast::error::RecvError::Closed)) => {
                                self.inner.closed.store(true, Ordering::Release);
                                return Ok(None);
                            }
                            Err(_) => {
                                self.inner.closed.store(true, Ordering::Release);
                                return Ok(None);
                            }
                        }
                    }
                }
            }
            // Register before re-checking so a concurrent `close()` cannot be
            // missed between the check and the await.
            let wake = self.inner.wake.notified();
            tokio::pin!(wake);
            wake.as_mut().enable();
            if self.inner.closed.load(Ordering::Acquire) {
                return Ok(None);
            }
            // Closing the manager ends every stream, buffered events first.
            let manager_wait = async {
                if let Some(state) = &self.inner.state {
                    state.wait_closed().await;
                } else {
                    std::future::pending::<()>().await;
                }
            };
            tokio::pin!(manager_wait);
            let received = tokio::select! {
                received = receiver.recv() => received,
                () = &mut wake => return Ok(None),
                () = &mut manager_wait => return Ok(None),
            };
            match received {
                Ok(event) => {
                    if let Some(value) = accept_event(&self.inner, event)? {
                        return Ok(Some(value));
                    }
                }
                // A lagged stream skips missed events (the same bounded
                // best-effort contract as the core event bus); it never buffers
                // unboundedly.
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => {
                    self.inner.closed.store(true, Ordering::Release);
                    return Ok(None);
                }
            }
        }
    }
}

fn event_value(event: &Event) -> std::result::Result<serde_json::Value, String> {
    // Serialize through the public shapes, not the core wire type: the core
    // status carries `width`/`length` and diagnostic raw bytes, while the
    // documented event uses `widthUm`/`lengthUm` and never exposes raw bytes.
    if let Event::PrinterStatus { id, status } = event {
        return Ok(serde_json::json!({
            "type": "printer-status",
            "id": id.to_string(),
            "status": status_value(status),
        }));
    }
    serde_json::to_value(event).map_err(|error| format!("serialize event: {error}"))
}

fn accept_event(
    inner: &EventQueueInner,
    event: Event,
) -> std::result::Result<Option<serde_json::Value>, String> {
    if let Some(job) = inner.job {
        if event_job_id(&event) != Some(job) {
            return Ok(None);
        }
        if terminal_event(&event, job) {
            inner.closed.store(true, Ordering::Release);
        }
    }
    event_value(&event).map(Some)
}

fn terminal_event(event: &Event, job: reyin::JobId) -> bool {
    matches!(
        event,
        Event::JobCompleted { job: id, .. }
            | Event::JobFailed { job: id, .. }
            | Event::JobCanceled { job: id, .. }
            if *id == job
    )
}

fn event_job_id(event: &Event) -> Option<reyin::JobId> {
    match event {
        Event::JobQueued { job, .. }
        | Event::JobProgress { job, .. }
        | Event::JobPaused { job, .. }
        | Event::JobResumed { job, .. }
        | Event::JobReconnecting { job, .. }
        | Event::JobCompleted { job, .. }
        | Event::JobFailed { job, .. }
        | Event::JobCanceled { job, .. } => Some(*job),
        _ => None,
    }
}

/// A QR suggestion for making a payload fit.
#[napi(object)]
#[derive(Clone)]
pub struct QrSuggestion {
    /// `shorter-format`, `drop-fields`, `larger-area` or `higher-dpi`.
    pub kind: String,
    /// Suggested shorter format, for `shorter-format`.
    pub format: Option<String>,
    /// Droppable field paths, for `drop-fields`.
    pub fields: Option<Vec<String>>,
    /// Required shortest side in micrometres, for `larger-area`.
    pub min_side_um: Option<i32>,
    /// Required resolution, for `higher-dpi`.
    pub dpi: Option<u16>,
}

fn qr_suggestion(suggestion: &reyin::qr::Suggestion) -> QrSuggestion {
    let mut out = QrSuggestion {
        kind: String::new(),
        format: None,
        fields: None,
        min_side_um: None,
        dpi: None,
    };
    match suggestion {
        reyin::qr::Suggestion::ShorterFormat(format) => {
            out.kind = "shorter-format".into();
            out.format = Some((*format).to_string());
        }
        reyin::qr::Suggestion::DropFields(fields) => {
            out.kind = "drop-fields".into();
            out.fields = Some(fields.clone());
        }
        reyin::qr::Suggestion::LargerArea { min_side } => {
            out.kind = "larger-area".into();
            out.min_side_um = Some(min_side.0);
        }
        reyin::qr::Suggestion::HigherDpi(dpi) => {
            out.kind = "higher-dpi".into();
            out.dpi = Some(*dpi);
        }
    }
    out
}

/// A QR symbol. `toSvg` renders it outside a label.
#[napi]
pub struct QrSymbol {
    matrix: reyin::qr::QrMatrix,
}

#[napi]
impl QrSymbol {
    /// Symbol version (1-40).
    #[napi(getter)]
    pub fn version(&self) -> u8 {
        self.matrix.version()
    }

    /// Modules per side.
    #[napi(getter)]
    pub fn size(&self) -> u8 {
        self.matrix.size()
    }

    /// Row-major module list (`true` = dark).
    #[napi(getter)]
    pub fn modules(&self) -> Vec<bool> {
        let size = u32::from(self.matrix.size());
        let mut modules = Vec::with_capacity((size * size) as usize);
        for y in 0..size {
            for x in 0..size {
                modules.push(self.matrix.module(x, y));
            }
        }
        modules
    }

    /// Render the symbol as an SVG string.
    #[napi]
    pub fn to_svg(&self, module_px: Option<f64>, quiet: Option<u8>) -> Result<String> {
        let module_px = match module_px {
            Some(px) if px.is_finite() && px > 0.0 => px as f32,
            Some(_) => return Err(unsupported("modulePx must be a positive number")),
            None => 4.0,
        };
        Ok(reyin::qr::to_svg(
            &self.matrix,
            module_px,
            quiet.unwrap_or(4),
        ))
    }
}

/// The outcome of a QR fit.
#[napi]
pub struct QrFitResult {
    result: reyin::qr::FitResult,
}

#[napi]
impl QrFitResult {
    /// Whether the payload fits.
    #[napi(getter)]
    pub fn fits(&self) -> bool {
        matches!(&self.result, reyin::qr::FitResult::Fits { .. })
    }

    /// `too-large` when it does not fit (a fit at level L is a fit, #75).
    #[napi(getter)]
    pub fn reason(&self) -> Option<&'static str> {
        match &self.result {
            reyin::qr::FitResult::Fits { .. } => None,
            // The core no longer returns `FitsOnlyAtL`; it stays a refusal so the typed
            // reason keeps one value until the core drops the variant.
            reyin::qr::FitResult::FitsOnlyAtL { .. } | reyin::qr::FitResult::TooLarge { .. } => {
                Some("too-large")
            }
        }
    }

    /// Symbol version, when it fits.
    #[napi(getter)]
    pub fn version(&self) -> Option<u8> {
        match &self.result {
            reyin::qr::FitResult::Fits { version, .. } => Some(*version),
            _ => None,
        }
    }

    /// ECC level (`l`, `m`, `q` or `h`), when it fits.
    #[napi(getter)]
    pub fn ecc(&self) -> Option<String> {
        match &self.result {
            reyin::qr::FitResult::Fits { ecc, .. } => Some(
                match ecc {
                    reyin::qr::Ecc::L => "l",
                    reyin::qr::Ecc::M => "m",
                    reyin::qr::Ecc::Q => "q",
                    reyin::qr::Ecc::H => "h",
                }
                .to_string(),
            ),
            _ => None,
        }
    }

    /// Module size in dots, when it fits.
    #[napi(getter)]
    pub fn module_dots(&self) -> Option<u32> {
        match &self.result {
            reyin::qr::FitResult::Fits { module_dots, .. } => Some(*module_dots),
            _ => None,
        }
    }

    /// Module size in micrometres, when it fits.
    #[napi(getter)]
    pub fn module_um(&self) -> Option<i32> {
        match &self.result {
            reyin::qr::FitResult::Fits { module_um, .. } => Some(module_um.0),
            _ => None,
        }
    }

    /// Symbol side including the quiet zone, micrometres, when it fits.
    #[napi(getter)]
    pub fn size_um(&self) -> Option<i32> {
        match &self.result {
            reyin::qr::FitResult::Fits { size, .. } => Some(size.0),
            _ => None,
        }
    }

    /// The encoded symbol, when it fits.
    #[napi(getter)]
    pub fn symbol(&self) -> Option<QrSymbol> {
        match &self.result {
            reyin::qr::FitResult::Fits { symbol, .. } => Some(QrSymbol {
                matrix: symbol.clone(),
            }),
            _ => None,
        }
    }

    /// Bytes over the version-40 capacity, when it is too large.
    #[napi(getter)]
    pub fn bytes_over(&self) -> Option<u32> {
        match &self.result {
            reyin::qr::FitResult::TooLarge { bytes_over, .. } => {
                Some(u32::try_from(*bytes_over).unwrap_or(u32::MAX))
            }
            _ => None,
        }
    }

    /// How to make the payload fit.
    #[napi(getter)]
    pub fn suggestions(&self) -> Vec<QrSuggestion> {
        match &self.result {
            reyin::qr::FitResult::Fits { .. } => Vec::new(),
            reyin::qr::FitResult::FitsOnlyAtL { suggestions }
            | reyin::qr::FitResult::TooLarge { suggestions, .. } => {
                suggestions.iter().map(qr_suggestion).collect()
            }
        }
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct QrAreaInput {
    width_dots: u32,
    height_dots: u32,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct QrLogoInput {
    width_um: i32,
    height_um: i32,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct QrFitRequestInput {
    area: QrAreaInput,
    dpi: serde_json::Value,
    #[serde(default)]
    ecc_min: Option<String>,
    #[serde(default)]
    min_module_um: Option<i32>,
    #[serde(default)]
    version: Option<u8>,
    #[serde(default)]
    logo: Option<QrLogoInput>,
    #[serde(default)]
    structured: Option<serde_json::Value>,
}

fn parse_dpi_value(value: &serde_json::Value) -> Result<Dpi> {
    let dpi = match value {
        serde_json::Value::Number(number) => {
            let value = number
                .as_u64()
                .and_then(|value| u16::try_from(value).ok())
                .ok_or_else(|| unsupported("dpi must be a positive integer"))?;
            Dpi::square(value)
        }
        serde_json::Value::Object(_) => serde_json::from_value::<Dpi>(value.clone())
            .map_err(|error| unsupported(format!("invalid dpi: {error}")))?,
        _ => return Err(unsupported("dpi must be a positive integer")),
    };
    if dpi.x == 0 || dpi.y == 0 {
        return Err(unsupported("dpi must be positive"));
    }
    Ok(dpi)
}

fn parse_ecc(name: Option<&str>) -> Result<reyin::qr::Ecc> {
    match name.unwrap_or("m").to_ascii_lowercase().as_str() {
        "l" => Ok(reyin::qr::Ecc::L),
        "m" => Ok(reyin::qr::Ecc::M),
        "q" => Ok(reyin::qr::Ecc::Q),
        "h" => Ok(reyin::qr::Ecc::H),
        other => Err(unsupported(format!(
            "eccMin must be l, m, q or h, got `{other}`"
        ))),
    }
}

fn parse_payload(value: serde_json::Value) -> Result<reyin::qr::Payload> {
    let payload: reyin::qr::Payload = serde_json::from_value(value)
        .map_err(|error| invalid_document(format!("invalid QR payload: {error}")))?;
    let problems: Vec<String> = payload
        .validate()
        .into_iter()
        .filter(|issue| matches!(issue.severity, reyin::qr::Severity::Error))
        .map(|issue| format!("{}: {}", issue.field, issue.message))
        .collect();
    if !problems.is_empty() {
        return Err(invalid_document(problems.join("; ")));
    }
    Ok(payload)
}

/// Fit a QR payload to an area. Throws `E_INVALID_DOCUMENT` for an invalid
/// payload and `E_UNSUPPORTED_OPTION` for an invalid request; a payload that does
/// not fit is a result with `reason: 'too-large'`, not an error.
#[napi]
pub fn qr_fit(payload: serde_json::Value, request: serde_json::Value) -> Result<QrFitResult> {
    let payload = parse_payload(payload)?;
    let request: QrFitRequestInput = serde_json::from_value(request)
        .map_err(|error| unsupported(format!("invalid fit request: {error}")))?;
    let dpi = parse_dpi_value(&request.dpi)?;
    let ecc_min = parse_ecc(request.ecc_min.as_deref())?;
    let structured = request.structured.map(parse_payload).transpose()?;
    // Build the encoded payload directly instead of `Payload::encode`: a payload
    // beyond the version-40 capacity is a valid fit request that must report
    // `too-large`, not an error.
    let data = payload.serialize_bytes();
    let eci_utf8 = !data.is_ascii();
    let encoded = reyin::qr::EncodedPayload { data, eci_utf8 };
    let mut fit = reyin::qr::FitRequest::new(
        encoded,
        (
            Dots(request.area.width_dots),
            Dots(request.area.height_dots),
        ),
        dpi,
    );
    fit.ecc_min = ecc_min;
    fit.min_module = Um(
        request.min_module_um.unwrap_or(400), /* QR_MIN_MODULE_UM */
    );
    fit.version = request.version;
    fit.logo = request.logo.map(|logo| reyin::qr::LogoSpec {
        width: Um(logo.width_um),
        height: Um(logo.height_um),
    });
    fit.structured = structured;
    Ok(QrFitResult {
        result: reyin::qr::fit(&fit),
    })
}

#[derive(Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PreviewOptionsInput {
    dpi: Option<u16>,
    head_width_dots: Option<u32>,
    feed_rotation: Option<Rotation>,
    language: Option<Language>,
    scale: Option<u8>,
    guides: Option<bool>,
    show_unprintable: Option<bool>,
    now: Option<String>,
}

/// The disclosed capability envelope a standalone preview is resolved against.
/// It accepts every core label mode, tracking mode and print method so a
/// document's printDefaults do not reject a preview for a feature that only the
/// real device knows about; values it cannot model (darkness, speed, offsets,
/// indexed rolls) are bounded or rejected and documented in the spec.
fn preview_capabilities(media: &MediaProfile, dpi: Dpi, head_width_dots: u32) -> CoreCapabilities {
    // Every tracking mode is accepted for previews: the synthetic envelope does
    // not know the real device, so a finite label may still be previewed with
    // continuous tracking (and vice versa) instead of failing on a feature the
    // printer alone decides.
    let features = Features::CUTTER
        | Features::TEAR_BAR
        | Features::GAP_SENSOR
        | Features::MARK_SENSOR
        | Features::CONTINUOUS;
    let max_length = media
        .size
        .length
        .map_or(1_000_000, |length| length.0.max(1_000_000));
    CoreCapabilities {
        resolutions: vec![dpi],
        max_width: Dots(head_width_dots),
        min_length: Um(1_000),
        max_length: Um(max_length),
        label_modes: vec![
            LabelMode::TearOff,
            LabelMode::PeelOff,
            LabelMode::Cutter,
            LabelMode::CutterDelayed,
            LabelMode::Rewind,
            LabelMode::Applicator,
            LabelMode::Kiosk,
        ],
        media_tracking: vec![
            MediaTracking::Gap,
            MediaTracking::Mark,
            MediaTracking::Continuous,
        ],
        print_methods: vec![PrintMethod::DirectThermal, PrintMethod::ThermalTransfer],
        darkness_pct: IntRange {
            min: 0,
            max: 100,
            default: 50,
        },
        speed_ips_x10: IntRange {
            min: 10,
            max: 100,
            default: 30,
        },
        tear_offset: None,
        media_offset: None,
        rolls: vec![Roll::Main, Roll::Auto],
        features,
        bidirectional: false,
    }
}

fn resolve_preview_options(
    options: &PrintOptions,
    capabilities: &CoreCapabilities,
) -> Result<reyin::options::ResolvedOptions> {
    options.resolve(capabilities).map_err(|violations| {
        let problems: Vec<String> = violations
            .iter()
            .map(|violation| {
                format!(
                    "{} = {} (allowed: {})",
                    violation.field, violation.value, violation.allowed
                )
            })
            .collect();
        unsupported(format!("invalid print options: {}", problems.join("; ")))
    })
}

/// Render a label document to a preview PNG at the given media and options.
/// This is the same 1-bit raster the engine prints, not a re-render.
#[napi]
pub async fn render_preview(
    doc: serde_json::Value,
    media: serde_json::Value,
    options: Option<serde_json::Value>,
) -> Result<Buffer> {
    let doc = LabelDocument::from_json_value(doc)
        .map_err(|error| invalid_document(format!("invalid label document: {error}")))?;
    let problems = doc.validate();
    if !problems.is_empty() {
        return Err(invalid_document(problems.join("; ")));
    }
    let media: MediaProfile = serde_json::from_value(media)
        .map_err(|error| invalid_document(format!("invalid media profile: {error}")))?;
    let problems = media.validate();
    if !problems.is_empty() {
        return Err(invalid_document(problems.join("; ")));
    }
    let options: PreviewOptionsInput = match options {
        Some(value) => serde_json::from_value(value)
            .map_err(|error| unsupported(format!("invalid preview options: {error}")))?,
        None => PreviewOptionsInput::default(),
    };
    let dpi = match (options.dpi, media.dpi) {
        (Some(dpi), _) if dpi > 0 => Dpi::square(dpi),
        (Some(_), _) => return Err(unsupported("dpi must be positive")),
        (None, reyin::media::DpiChoice::Fixed(dpi)) if dpi.x > 0 && dpi.y > 0 => dpi,
        _ => Dpi::square(203),
    };
    let head_width_dots = options
        .head_width_dots
        .unwrap_or_else(|| media.size.width.to_dots(dpi.x).0.max(1));
    if head_width_dots == 0 {
        return Err(unsupported("headWidthDots must be positive"));
    }
    let mut print_options = doc.print_defaults.clone().over(&media.options);
    if print_options.media_size.is_none() {
        print_options.media_size = Some(media.size);
    }
    let resolved = resolve_preview_options(
        &print_options,
        &preview_capabilities(&media, dpi, head_width_dots),
    )?;
    let mut target_media = media.clone();
    target_media.size = resolved.media_size;
    let target = reyin::render::DeviceTarget {
        dpi: resolved.resolution,
        head_width: Dots(head_width_dots),
        feed_rotation: options.feed_rotation.unwrap_or(Rotation::R0),
        media: target_media,
        language: options.language.unwrap_or(Language::Zpl),
        options: resolved,
    };
    let now = match options.now {
        Some(now) => {
            time::OffsetDateTime::parse(&now, &time::format_description::well_known::Rfc3339)
                .map_err(|error| unsupported(format!("invalid now (RFC 3339 expected): {error}")))?
        }
        None => time::OffsetDateTime::now_utc(),
    };
    let renderer = reyin::render::Renderer::new(reyin::render::FontSet::bundled());
    let layout = renderer
        .layout(&doc, &reyin::render::NoAssets, &target, now)
        .map_err(|error| core_error(error.into_model_error()))?;
    let preview = reyin::render::PreviewOptions {
        scale: options.scale.unwrap_or(1),
        guides: options.guides.unwrap_or(false),
        show_unprintable: options.show_unprintable.unwrap_or(false),
    };
    let png = renderer.preview_png(&layout, preview).map_err(core_error)?;
    Ok(Buffer::from(png))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn hello_media() -> MediaProfile {
        serde_json::from_str(include_str!("../examples/hello-media.json")).unwrap()
    }

    #[test]
    fn insecure_channel_code_reaches_the_binding_error() {
        let error = core_error(reyin::Error::new(
            reyin::ErrorCode::EInsecureChannel,
            "refused",
        ));
        assert!(
            error.reason.starts_with("E_INSECURE_CHANNEL"),
            "{}",
            error.reason
        );
    }

    #[test]
    fn enum_wire_names_match_the_shared_contract() {
        assert_eq!(json_str(&reyin::status::PrinterState::Idle), "idle");
        assert_eq!(
            json_str(&reyin::status::PrinterState::Processing),
            "processing"
        );
        assert_eq!(
            json_str(&reyin::transport::TransportKind::BtClassic),
            "bt-classic"
        );
    }

    #[test]
    fn preview_capabilities_support_continuous_stock() {
        let mut media = hello_media();
        media.kind = reyin::media::MediaKind::Continuous;
        media.size.length = None;
        let caps = preview_capabilities(&media, Dpi::square(203), 400);
        assert!(caps.features.contains(Features::CONTINUOUS));
        assert_eq!(caps.max_length, Um(1_000_000));
        assert_eq!(caps.resolutions, vec![Dpi::square(203)]);
        assert_eq!(caps.max_width, Dots(400));
    }

    #[test]
    fn terminal_events_are_recognized_per_job() {
        let job = reyin::JobId::new();
        assert!(terminal_event(&Event::JobCompleted { job }, job));
        assert!(terminal_event(
            &Event::JobFailed {
                job,
                error: reyin::ErrorCode::EInternal
            },
            job
        ));
        assert!(!terminal_event(
            &Event::JobQueued {
                job,
                printer: PrinterId("printer".into())
            },
            job
        ));
        assert!(!terminal_event(
            &Event::JobCompleted { job },
            reyin::JobId::new()
        ));
    }

    #[test]
    fn transport_kinds_parse_from_the_public_names() {
        for (name, kind) in [
            ("usb", TransportKind::Usb),
            ("bt-classic", TransportKind::BtClassic),
            ("ble", TransportKind::Ble),
            ("tcp", TransportKind::Tcp),
            ("sim", TransportKind::Sim),
        ] {
            let parsed: TransportKind =
                serde_json::from_value(serde_json::Value::String(name.into())).unwrap();
            assert_eq!(parsed, kind);
        }
        assert!(
            serde_json::from_value::<TransportKind>(serde_json::Value::String("serial".into()))
                .is_err()
        );
    }

    #[test]
    fn printer_status_events_use_the_public_shape() {
        let status: PrinterStatus = serde_json::from_value(serde_json::json!({
            "state": "processing",
            "reasons": ["media-empty"],
            "media": {
                "width": 50000,
                "length": 30000,
                "kind": "die-cut",
                "tracking": "gap",
                "vendorCode": "DK-1"
            },
            "labelsPrinted": 42,
            "batchRemaining": 3,
            "pageCompleted": true,
            "raw": [1, 2, 3]
        }))
        .unwrap();
        let event = Event::PrinterStatus {
            id: PrinterId("printer-1".into()),
            status,
        };
        let value = event_value(&event).unwrap();
        assert_eq!(value["type"], "printer-status");
        assert_eq!(value["id"], "printer-1");
        let status = &value["status"];
        assert_eq!(status["state"], "processing");
        assert_eq!(status["reasons"][0], "media-empty");
        assert_eq!(status["media"]["widthUm"], 50_000);
        assert_eq!(status["media"]["lengthUm"], 30_000);
        assert_eq!(status["media"]["kind"], "die-cut");
        assert_eq!(status["media"]["vendorCode"], "DK-1");
        assert!(status["media"].get("width").is_none());
        assert!(status["media"].get("length").is_none());
        assert_eq!(status["labelsPrinted"], 42);
        assert_eq!(status["batchRemaining"], 3);
        assert_eq!(status["pageCompleted"], true);
        assert!(status.get("raw").is_none());
    }

    #[tokio::test]
    async fn lagged_event_stream_skips_missed_events_and_continues() {
        let (tx, rx) = broadcast::channel::<Event>(2);
        let queue = EventQueue::new(rx, None, None);
        for index in 0..10 {
            tx.send(Event::PrinterRemoved {
                id: PrinterId(format!("p{index}")),
            })
            .unwrap();
        }
        let first = queue.next_event().await.unwrap().unwrap();
        let second = queue.next_event().await.unwrap().unwrap();
        // Capacity 2 retains only the newest events; the skipped ones are not
        // replayed and the stream keeps working.
        assert_eq!(first["type"], "printer-removed");
        assert_eq!(first["id"], "p8");
        assert_eq!(second["id"], "p9");
    }

    #[tokio::test]
    async fn closing_an_event_stream_wakes_a_pending_next() {
        let (_tx, rx) = broadcast::channel::<Event>(4);
        let queue = EventQueue::new(rx, None, None);
        let inner = Arc::clone(&queue.inner);
        let closer = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            inner.closed.store(true, Ordering::Release);
            inner.wake.notify_waiters();
        });
        let value = tokio::time::timeout(Duration::from_secs(1), queue.next_event())
            .await
            .expect("next() must wake when the stream closes")
            .unwrap();
        assert!(value.is_none());
        closer.await.unwrap();
    }
    #[test]
    fn preview_capabilities_accept_continuous_tracking_for_finite_media() {
        let media = hello_media();
        assert!(media.size.length.is_some());
        let caps = preview_capabilities(&media, Dpi::square(203), 400);
        assert!(caps.features.contains(Features::CONTINUOUS));
        assert!(caps.media_tracking.contains(&MediaTracking::Continuous));
        let options = PrintOptions {
            media_size: Some(media.size),
            media_tracking: Some(MediaTracking::Continuous),
            ..Default::default()
        };
        assert!(
            options.resolve(&caps).is_ok(),
            "finite media must allow a continuous-tracking preview"
        );
    }

    #[tokio::test]
    async fn close_times_out_on_a_held_engine_and_finishes_in_the_background() {
        let directory =
            std::env::temp_dir().join(format!("reyin-node-close-{}", reyin::JobId::new()));
        let provider = reyin::sim::SimProvider::new();
        let manager = CoreManager::builder()
            .data_dir(&directory)
            .driver(Arc::new(reyin_driver_zpl::ZplDriver))
            .transport(Arc::new(provider))
            .build()
            .await
            .unwrap();
        let state = Arc::new(ManagerState::new(manager));
        // A deliberately slow in-flight holder (for example a hung status call):
        // it keeps one engine clone alive past the close budget.
        let held = state
            .core
            .lock()
            .expect("manager lock")
            .clone()
            .expect("engine");
        let first = close_manager(Arc::clone(&state), Duration::from_millis(20)).await;
        assert!(
            matches!(first, Err(CloseError::Timeout)),
            "close must report a bounded timeout while the clone is held"
        );
        assert!(state.is_closed(), "streams close before shutdown finishes");
        drop(held);
        tokio::time::timeout(Duration::from_secs(5), state.wait_shutdown_complete())
            .await
            .expect("background shutdown must finish once the holder drops");
        let second = close_manager(Arc::clone(&state), Duration::from_millis(100)).await;
        assert!(
            matches!(second, Err(CloseError::AlreadyClosed)),
            "a later close sees the completed shutdown"
        );
        let _ = std::fs::remove_dir_all(&directory);
    }
}
