//! Native extension module for the \`reyin\` Python package.
//!
//! The module is deliberately thin: it exposes the Rust engine with primitive
//! arguments and JSON-shaped results, and every blocking operation detaches the
//! GIL. The typed Python layer in \`bindings/python/python/reyin\` wraps these
//! primitives in dataclasses, asyncio helpers and the \`sync\` facade.
#![allow(missing_docs)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pyo3::conversion::IntoPyObjectExt;
use pyo3::exceptions::{PyRuntimeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict, PyList};
use reyin::qr::{Ecc, FitRequest, FitResult, Suggestion};
use reyin::{
    Capabilities, Document as CoreDocument, DocumentFormat, Error as CoreError, ErrorCode, Event,
    JobFilter, JobId, JobInfo, JobOrigin, JobState, Language, Manager as CoreManager, MediaProfile,
    PrintOptions, PrinterId, PrinterInfo, ResumeFrom, Roll, SubmitRequest, Um,
};
use serde_json::Value as Json;
use time::format_description::well_known::Rfc3339;
use tokio::sync::broadcast;

const POLL: Duration = Duration::from_millis(50);

pyo3::create_exception!(
    reyin._native,
    ReyinError,
    pyo3::exceptions::PyException,
    "A Reyin engine error with code, message and retryable fields."
);

/// Build a Python exception with the stable error fields.
fn coded_pyerr(py: Python<'_>, code: &str, message: String, retryable: bool) -> PyErr {
    let error_type = py.get_type::<ReyinError>();
    match error_type.call1((message,)) {
        Ok(instance) => {
            let _ = instance.setattr("code", code);
            let _ = instance.setattr("retryable", retryable);
            PyErr::from_value(instance)
        }
        Err(fallback) => fallback,
    }
}

/// Build a Python exception carrying the stable engine error fields.
fn reyin_pyerr(py: Python<'_>, error: CoreError) -> PyErr {
    let CoreError {
        code,
        message,
        retryable,
        ..
    } = error;
    coded_pyerr(py, code.as_str(), message, retryable)
}

/// A closed handle reports the binding-level code `E_CLOSED`, the same string
/// the Node.js and Dart bindings use, so misuse is not mistaken for an engine fault.
fn closed_error(py: Python<'_>) -> PyErr {
    coded_pyerr(py, "E_CLOSED", "manager is closed".to_string(), false)
}

fn duration_seconds(_py: Python<'_>, value: f64, what: &str) -> PyResult<Duration> {
    if !value.is_finite() || value < 0.0 {
        return Err(PyValueError::new_err(format!(
            "{what} must be a finite number of seconds >= 0"
        )));
    }
    Duration::try_from_secs_f64(value)
        .map_err(|_| PyValueError::new_err(format!("{what} is too large for a Duration")))
}

fn parse_json<T: serde::de::DeserializeOwned>(
    json: &str,
    code: ErrorCode,
    what: &str,
) -> Result<T, CoreError> {
    serde_json::from_str(json)
        .map_err(|error| CoreError::new(code, format!("invalid {what}: {error}")))
}

fn json_to_py(py: Python<'_>, value: &Json) -> PyResult<Py<PyAny>> {
    Ok(match value {
        Json::Null => py.None(),
        Json::Bool(inner) => inner.into_py_any(py)?,
        Json::Number(number) => {
            if let Some(inner) = number.as_i64() {
                inner.into_py_any(py)?
            } else if let Some(inner) = number.as_u64() {
                inner.into_py_any(py)?
            } else {
                number.as_f64().unwrap_or(0.0).into_py_any(py)?
            }
        }
        Json::String(inner) => inner.clone().into_py_any(py)?,
        Json::Array(items) => {
            let converted = items
                .iter()
                .map(|item| json_to_py(py, item))
                .collect::<PyResult<Vec<_>>>()?;
            let list = PyList::new(py, converted)?;
            list.into_any().unbind()
        }
        Json::Object(map) => {
            let dict = PyDict::new(py);
            for (key, inner) in map {
                dict.set_item(key, json_to_py(py, inner)?)?;
            }
            dict.into_any().unbind()
        }
    })
}

/// A JSON value as a Python object, or \`None\` when serialization fails.
fn value_to_py<T: serde::Serialize>(py: Python<'_>, value: &T) -> PyResult<Py<PyAny>> {
    json_to_py(py, &serde_json::to_value(value).unwrap_or(Json::Null))
}

fn rfc3339(value: &time::OffsetDateTime) -> String {
    value.format(&Rfc3339).unwrap_or_default()
}

fn state_name(state: JobState) -> &'static str {
    match state {
        JobState::Pending => "pending",
        JobState::Processing => "processing",
        JobState::Paused => "paused",
        JobState::Reconnecting => "reconnecting",
        JobState::Held => "held",
        JobState::Completed => "completed",
        JobState::Canceled => "canceled",
        JobState::Failed => "failed",
        // JobState is non_exhaustive: report an unknown state honestly.
        _ => "unknown",
    }
}

fn state_from_name(name: &str) -> Result<JobState, CoreError> {
    match name {
        "pending" => Ok(JobState::Pending),
        "processing" => Ok(JobState::Processing),
        "paused" => Ok(JobState::Paused),
        "reconnecting" => Ok(JobState::Reconnecting),
        "held" => Ok(JobState::Held),
        "completed" => Ok(JobState::Completed),
        "canceled" => Ok(JobState::Canceled),
        "failed" => Ok(JobState::Failed),
        other => Err(CoreError::new(
            ErrorCode::EInvalidDocument,
            format!("unknown job state: {other}"),
        )),
    }
}

fn parse_format(value: &str) -> Result<DocumentFormat, CoreError> {
    Ok(match value {
        "png" => DocumentFormat::Png,
        "jpeg" | "jpg" => DocumentFormat::Jpeg,
        "pwg" | "pwg-raster" => DocumentFormat::PwgRaster,
        "urf" => DocumentFormat::Urf,
        "pdf" => DocumentFormat::Pdf,
        other => {
            return Err(CoreError::new(
                ErrorCode::EUnsupportedFormat,
                format!("unsupported document format: {other}"),
            ));
        }
    })
}

fn parse_language(value: &str) -> Language {
    match value {
        "zpl" => Language::Zpl,
        "epl" => Language::Epl,
        "tspl" => Language::Tspl,
        "cpcl" => Language::Cpcl,
        "escpos" | "esc/pos" => Language::EscPos,
        "brother-raster" | "brother_raster" => Language::BrotherRaster,
        "dymo-lw" | "dymo" => Language::DymoLw,
        "niimbot" => Language::Niimbot,
        "catprinter" | "cat-printer" => Language::CatPrinter,
        other => Language::Other(other.to_string()),
    }
}

fn event_job(event: &Event) -> Option<JobId> {
    match event {
        Event::JobQueued { job, .. }
        | Event::JobProgress { job, .. }
        | Event::JobPaused { job, .. }
        | Event::JobResumed { job, .. }
        | Event::JobReconnecting { job, .. }
        | Event::JobCompleted { job, .. }
        | Event::JobFailed { job, .. }
        | Event::JobCanceled { job, .. } => Some(*job),
        Event::PrinterAdded { .. } | Event::PrinterRemoved { .. } | Event::PrinterStatus { .. } => {
            None
        }
        // Event is non_exhaustive: a future event is not tied to a job until the
        // binding learns about it.
        _ => None,
    }
}

/// Shared engine state owned by a Python manager and its printer/job handles.
struct Inner {
    runtime: Arc<tokio::runtime::Runtime>,
    manager: CoreManager,
    simulator: bool,
    closed: AtomicBool,
}

impl Inner {
    fn check_open(&self, py: Python<'_>) -> PyResult<()> {
        if self.closed.load(Ordering::Acquire) {
            return Err(closed_error(py));
        }
        Ok(())
    }
}

/// A job document, opaque to Python until it is submitted.
#[pyclass(name = "Document", skip_from_py_object)]
#[derive(Clone)]
struct PyDocument {
    inner: CoreDocument,
}

#[pymethods]
impl PyDocument {
    #[staticmethod]
    fn path(py: Python<'_>, format: &str, path: &str) -> PyResult<Self> {
        let format = parse_format(format).map_err(|error| reyin_pyerr(py, error))?;
        Ok(Self {
            inner: CoreDocument::File {
                format: Some(format),
                path: PathBuf::from(path),
            },
        })
    }

    /// A file whose format is detected from its content.
    #[staticmethod]
    fn detect(path: &str) -> Self {
        Self {
            inner: CoreDocument::File {
                format: None,
                path: PathBuf::from(path),
            },
        }
    }

    #[staticmethod]
    fn bytes(py: Python<'_>, format: &str, data: Vec<u8>) -> PyResult<Self> {
        let format = parse_format(format).map_err(|error| reyin_pyerr(py, error))?;
        Ok(Self {
            inner: CoreDocument::Bytes {
                format,
                data: data.into(),
            },
        })
    }

    #[staticmethod]
    fn raw(path: &str, language: &str) -> Self {
        Self {
            inner: CoreDocument::File {
                format: Some(DocumentFormat::Raw(parse_language(language))),
                path: PathBuf::from(path),
            },
        }
    }

    #[staticmethod]
    fn raw_bytes(language: &str, data: Vec<u8>) -> Self {
        Self {
            inner: CoreDocument::Bytes {
                format: DocumentFormat::Raw(parse_language(language)),
                data: data.into(),
            },
        }
    }

    /// A label document (\`label.json\`) with optional data-merge records.
    #[staticmethod]
    fn label(py: Python<'_>, document_json: &str, records_json: Option<&str>) -> PyResult<Self> {
        let doc: reyin::LabelDocument =
            parse_json(document_json, ErrorCode::EInvalidDocument, "label document")
                .map_err(|error| reyin_pyerr(py, error))?;
        let data: Vec<serde_json::Map<String, Json>> = match records_json {
            Some(records) => parse_json(records, ErrorCode::EInvalidDocument, "label data records")
                .map_err(|error| reyin_pyerr(py, error))?,
            None => Vec::new(),
        };
        Ok(Self {
            inner: CoreDocument::Label {
                doc: Box::new(doc),
                data,
            },
        })
    }

    fn __repr__(&self) -> String {
        format!("Document({:?})", self.inner)
    }
}

/// A manager handle: owns the Tokio runtime and the core engine.
#[pyclass(name = "Manager")]
struct PyManager {
    inner: Mutex<Option<Arc<Inner>>>,
}

impl PyManager {
    fn handle(&self, py: Python<'_>) -> PyResult<Arc<Inner>> {
        let guard = self
            .inner
            .lock()
            .map_err(|_| PyRuntimeError::new_err("manager lock poisoned"))?;
        match guard.as_ref() {
            Some(inner) if !inner.closed.load(Ordering::Acquire) => Ok(Arc::clone(inner)),
            _ => Err(closed_error(py)),
        }
    }
}

#[pymethods]
impl PyManager {
    #[staticmethod]
    #[pyo3(signature = (data_dir, simulator=false, pdf_input=false))]
    fn create(
        py: Python<'_>,
        data_dir: String,
        simulator: bool,
        pdf_input: bool,
    ) -> PyResult<Self> {
        let path = PathBuf::from(data_dir);
        let result: Result<Inner, CoreError> = py.detach(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .map_err(|error| {
                    CoreError::new(
                        ErrorCode::EInternal,
                        format!("create Tokio runtime: {error}"),
                    )
                })?;
            let builder = if simulator {
                let provider = reyin::sim::SimProvider::new();
                provider.add(reyin::sim::SimDevice::new(
                    reyin::sim::Emulator::Zpl,
                    "zebra-zd421-203",
                    "python-sim",
                ));
                reyin::Manager::builder()
                    .driver(Arc::new(reyin_driver_zpl::ZplDriver))
                    .transport(Arc::new(provider))
            } else {
                reyin::manager()
            };
            // PDF input is off unless the caller passes pdf_input=True, because the renderer
            // has no sandbox; hayro then renders in this process.
            let builder = if pdf_input {
                builder.pdf_backend(Arc::new(reyin::pdf::hayro::HayroBackend))
            } else {
                builder
            };
            let manager = runtime.block_on(builder.data_dir(path.as_path()).build())?;
            Ok(Inner {
                runtime: Arc::new(runtime),
                manager,
                simulator,
                closed: AtomicBool::new(false),
            })
        });
        match result {
            Ok(inner) => Ok(Self {
                inner: Mutex::new(Some(Arc::new(inner))),
            }),
            Err(error) => Err(reyin_pyerr(py, error)),
        }
    }

    #[pyo3(signature = (timeout=5.0))]
    fn discover(&self, py: Python<'_>, timeout: f64) -> PyResult<Vec<Py<PyAny>>> {
        let inner = self.handle(py)?;
        let timeout = duration_seconds(py, timeout, "timeout")?;
        let printers = py
            .detach(move || inner.runtime.block_on(inner.manager.discover(timeout)))
            .map_err(|error| reyin_pyerr(py, error))?;
        printers
            .iter()
            .map(|printer| printer_info_dict(py, printer))
            .collect()
    }

    fn printers(&self, py: Python<'_>) -> PyResult<Vec<Py<PyAny>>> {
        let inner = self.handle(py)?;
        let printers = py.detach(move || inner.runtime.block_on(inner.manager.printers()));
        printers
            .iter()
            .map(|printer| printer_info_dict(py, printer))
            .collect()
    }

    fn printer(&self, py: Python<'_>, id: &str) -> PyResult<PyPrinter> {
        let inner = self.handle(py)?;
        let printer_id = PrinterId(id.to_string());
        let check = Arc::clone(&inner);
        let printer_id_for_check = printer_id.clone();
        py.detach(move || {
            check
                .runtime
                .block_on(check.manager.printer(&printer_id_for_check))
        })
        .map_err(|error| reyin_pyerr(py, error))?;
        Ok(PyPrinter {
            inner,
            id: printer_id,
        })
    }

    fn job(&self, py: Python<'_>, id: &str) -> PyResult<PyJob> {
        let inner = self.handle(py)?;
        let job_id = parse_job_id(py, id)?;
        let check = Arc::clone(&inner);
        py.detach(move || check.runtime.block_on(check.manager.job(&job_id)))
            .map_err(|error| reyin_pyerr(py, error))?;
        Ok(PyJob { inner, id: job_id })
    }

    #[pyo3(signature = (printer=None, states=None, limit=50, before=None))]
    fn jobs(
        &self,
        py: Python<'_>,
        printer: Option<String>,
        states: Option<Vec<String>>,
        limit: u32,
        before: Option<String>,
    ) -> PyResult<Vec<Py<PyAny>>> {
        let inner = self.handle(py)?;
        let mut filter = JobFilter {
            printer: printer.map(PrinterId),
            states: Vec::new(),
            limit,
            before: before.map(|value| parse_job_id(py, &value)).transpose()?,
        };
        if let Some(names) = states {
            for name in names {
                filter
                    .states
                    .push(state_from_name(&name).map_err(|error| reyin_pyerr(py, error))?);
            }
        }
        let jobs = py
            .detach(move || inner.runtime.block_on(inner.manager.jobs(filter)))
            .map_err(|error| reyin_pyerr(py, error))?;
        jobs.iter().map(|job| job_info_dict(py, job)).collect()
    }

    fn job_info(&self, py: Python<'_>, id: &str) -> PyResult<Py<PyAny>> {
        let inner = self.handle(py)?;
        let job_id = parse_job_id(py, id)?;
        let info = py
            .detach(move || {
                inner.runtime.block_on(async {
                    let job = inner.manager.job(&job_id).await?;
                    job.info().await
                })
            })
            .map_err(|error| reyin_pyerr(py, error))?;
        job_info_dict(py, &info)
    }

    fn job_wait(&self, py: Python<'_>, id: &str) -> PyResult<Py<PyAny>> {
        let inner = self.handle(py)?;
        let job_id = parse_job_id(py, id)?;
        let info = py
            .detach(move || {
                inner.runtime.block_on(async {
                    let job = inner.manager.job(&job_id).await?;
                    job.wait().await
                })
            })
            .map_err(|error| reyin_pyerr(py, error))?;
        job_info_dict(py, &info)
    }

    fn job_cancel(&self, py: Python<'_>, id: &str) -> PyResult<()> {
        self.job_command(py, id, |job| async move { job.cancel().await })
    }

    fn job_hold(&self, py: Python<'_>, id: &str) -> PyResult<()> {
        self.job_command(py, id, |job| async move { job.hold().await })
    }

    fn job_release(&self, py: Python<'_>, id: &str) -> PyResult<()> {
        self.job_command(py, id, |job| async move { job.release().await })
    }

    #[pyo3(signature = (id, from_label=None, skip=false))]
    fn job_resume(
        &self,
        py: Python<'_>,
        id: &str,
        from_label: Option<u32>,
        skip: bool,
    ) -> PyResult<()> {
        let from = resume_from(from_label, skip);
        self.job_command(py, id, move |job| async move { job.resume(from).await })
    }

    fn events(&self, py: Python<'_>) -> PyResult<PyEventStream> {
        let inner = self.handle(py)?;
        Ok(PyEventStream::new(inner, None))
    }

    fn shutdown(&self, py: Python<'_>) -> PyResult<()> {
        let inner = {
            let mut guard = self
                .inner
                .lock()
                .map_err(|_| PyRuntimeError::new_err("manager lock poisoned"))?;
            guard.take()
        };
        let Some(inner) = inner else {
            return Ok(());
        };
        inner.closed.store(true, Ordering::Release);
        let manager = inner.manager.clone();
        py.detach(move || inner.runtime.block_on(manager.shutdown()))
            .map_err(|error| reyin_pyerr(py, error))
    }

    fn close(&self, py: Python<'_>) -> PyResult<()> {
        self.shutdown(py)
    }

    fn __enter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    #[pyo3(signature = (_exc_type, _exc_value, _traceback))]
    fn __exit__(
        &self,
        py: Python<'_>,
        _exc_type: Option<Py<PyAny>>,
        _exc_value: Option<Py<PyAny>>,
        _traceback: Option<Py<PyAny>>,
    ) -> PyResult<bool> {
        self.shutdown(py)?;
        Ok(false)
    }

    fn __repr__(&self) -> String {
        match self.inner.lock() {
            Ok(guard) if guard.is_some() => "Manager(open)".to_string(),
            _ => "Manager(closed)".to_string(),
        }
    }
}

impl PyManager {
    fn job_command<F, Fut>(&self, py: Python<'_>, id: &str, command: F) -> PyResult<()>
    where
        F: FnOnce(reyin::Job) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<(), CoreError>> + Send,
    {
        let inner = self.handle(py)?;
        let job_id = parse_job_id(py, id)?;
        py.detach(move || {
            inner.runtime.block_on(async {
                let job = inner.manager.job(&job_id).await?;
                command(job).await
            })
        })
        .map_err(|error| reyin_pyerr(py, error))
    }
}

fn resume_from(from_label: Option<u32>, skip: bool) -> ResumeFrom {
    if skip {
        ResumeFrom::Skip
    } else if let Some(label) = from_label {
        ResumeFrom::Label(label)
    } else {
        ResumeFrom::FirstUnconfirmed
    }
}

fn parse_job_id(_py: Python<'_>, value: &str) -> PyResult<JobId> {
    serde_json::from_value::<JobId>(Json::String(value.to_string()))
        .map_err(|error| PyValueError::new_err(format!("invalid job id {value:?}: {error}")))
}

fn printer_info_dict(py: Python<'_>, info: &PrinterInfo) -> PyResult<Py<PyAny>> {
    let last_seen = info
        .last_seen
        .as_ref()
        .map_or(Json::Null, |value| Json::String(rfc3339(value)));
    let value = serde_json::json!({
        "id": info.id.to_string(),
        "name": info.name.clone(),
        "profile_id": info.profile_id.clone(),
        "address": serde_json::to_value(&info.address).unwrap_or(Json::Null),
        "state": serde_json::to_value(info.state).unwrap_or(Json::Null),
        "needs_setup": info.needs_setup,
        "last_seen": last_seen,
    });
    json_to_py(py, &value)
}

fn job_info_dict(py: Python<'_>, info: &JobInfo) -> PyResult<Py<PyAny>> {
    let pause_reason = match &info.pause_reason {
        Some(reason) => serde_json::to_value(reason).unwrap_or(Json::Null),
        None => Json::Null,
    };
    let origin = serde_json::to_value(&info.origin).unwrap_or(Json::Null);
    let error = match info.error {
        Some(code) => Json::String(code.as_str().to_string()),
        None => Json::Null,
    };
    let value = serde_json::json!({
        "id": info.id.to_string(),
        "printer": info.printer.to_string(),
        "state": state_name(info.state),
        "pause_reason": pause_reason,
        "title": info.title.clone(),
        "origin": origin,
        "labels_total": info.labels_total,
        "labels_sent": info.labels_sent,
        "labels_confirmed": info.labels_confirmed,
        "error": error,
        "created": rfc3339(&info.created),
        "updated": rfc3339(&info.updated),
    });
    json_to_py(py, &value)
}

/// A printer handle.
#[pyclass(name = "Printer")]
struct PyPrinter {
    inner: Arc<Inner>,
    id: PrinterId,
}

impl PyPrinter {
    fn with_printer<T, F>(&self, py: Python<'_>, operation: F) -> PyResult<T>
    where
        T: Send + 'static,
        F: FnOnce(
                reyin::Printer,
            ) -> std::pin::Pin<
                Box<dyn std::future::Future<Output = Result<T, CoreError>> + Send>,
            > + Send
            + 'static,
    {
        self.inner.check_open(py)?;
        let inner = Arc::clone(&self.inner);
        let id = self.id.clone();
        py.detach(move || {
            inner.runtime.block_on(async {
                let printer = inner.manager.printer(&id).await?;
                operation(printer).await
            })
        })
        .map_err(|error| reyin_pyerr(py, error))
    }
}

#[pymethods]
impl PyPrinter {
    #[getter]
    fn id(&self) -> String {
        self.id.to_string()
    }

    fn info(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.inner.check_open(py)?;
        let inner = Arc::clone(&self.inner);
        let id = self.id.clone();
        let info = py
            .detach(move || {
                inner
                    .runtime
                    .block_on(inner.manager.printers())
                    .into_iter()
                    .find(|printer| printer.id == id)
            })
            .ok_or_else(|| {
                reyin_pyerr(
                    py,
                    CoreError::new(
                        ErrorCode::EPrinterNotFound,
                        format!("printer not found: {}", self.id),
                    ),
                )
            })?;
        printer_info_dict(py, &info)
    }

    fn status(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let status = self.with_printer(py, |printer| {
            Box::pin(async move { printer.status().await })
        })?;
        let mut value = serde_json::to_value(&status).unwrap_or(Json::Null);
        if let Json::Object(map) = &mut value {
            map.remove("raw");
        }
        json_to_py(py, &value)
    }

    fn capabilities(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let capabilities: Capabilities = self.with_printer(py, |printer| {
            Box::pin(async move { printer.capabilities().await })
        })?;
        value_to_py(py, &capabilities)
    }

    fn active_media(&self, py: Python<'_>, roll_json: &str) -> PyResult<Py<PyAny>> {
        let roll: Roll = parse_json(roll_json, ErrorCode::EInvalidDocument, "roll")
            .map_err(|error| reyin_pyerr(py, error))?;
        let media: Option<MediaProfile> = self.with_printer(py, move |printer| {
            Box::pin(async move { Ok(printer.active_media(roll).await) })
        })?;
        match media {
            Some(media) => value_to_py(py, &media),
            None => Ok(py.None()),
        }
    }

    fn set_media(&self, py: Python<'_>, roll_json: &str, media_json: &str) -> PyResult<()> {
        let roll: Roll = parse_json(roll_json, ErrorCode::EInvalidDocument, "roll")
            .map_err(|error| reyin_pyerr(py, error))?;
        let media: MediaProfile =
            parse_json(media_json, ErrorCode::EInvalidDocument, "media profile")
                .map_err(|error| reyin_pyerr(py, error))?;
        self.with_printer(py, move |printer| {
            Box::pin(async move { printer.set_media(roll, media).await })
        })
    }

    fn apply_settings(&self, py: Python<'_>, options_json: &str) -> PyResult<()> {
        let options: PrintOptions =
            parse_json(options_json, ErrorCode::EInvalidDocument, "print options")
                .map_err(|error| reyin_pyerr(py, error))?;
        self.with_printer(py, move |printer| {
            Box::pin(async move { printer.apply_settings(&options).await })
        })
    }

    fn calibrate(&self, py: Python<'_>) -> PyResult<Option<i32>> {
        let measured: Option<Um> = self.with_printer(py, |printer| {
            Box::pin(async move { printer.calibrate().await })
        })?;
        Ok(measured.map(|length| length.0))
    }

    fn identify(&self, py: Python<'_>) -> PyResult<()> {
        self.with_printer(py, |printer| {
            Box::pin(async move { printer.identify().await })
        })
    }

    #[pyo3(signature = (document, options_json, title="", hold=false))]
    fn submit(
        &self,
        py: Python<'_>,
        document: &PyDocument,
        options_json: &str,
        title: &str,
        hold: bool,
    ) -> PyResult<PyJob> {
        let options = self.options(py, options_json)?;
        let document = document.inner.clone();
        let title = title.to_string();
        self.inner.check_open(py)?;
        let inner = Arc::clone(&self.inner);
        let id = self.id.clone();
        let job_id = py
            .detach(move || {
                inner.runtime.block_on(async {
                    let printer = inner.manager.printer(&id).await?;
                    let request = SubmitRequest {
                        document,
                        options,
                        title,
                        origin: JobOrigin::Api,
                        hold,
                        reprint_safe: false,
                        contains_secrets: false,
                        render_time: None,
                        untrusted_values: false,
                        value_source: Default::default(),
                    };
                    Ok(printer.submit_with(request).await?.id())
                })
            })
            .map_err(|error| reyin_pyerr(py, error))?;
        Ok(PyJob {
            inner: Arc::clone(&self.inner),
            id: job_id,
        })
    }

    #[pyo3(signature = (document, options_json))]
    fn print(
        &self,
        py: Python<'_>,
        document: &PyDocument,
        options_json: &str,
    ) -> PyResult<Py<PyAny>> {
        let job = self.submit(py, document, options_json, "", false)?;
        job.wait_info(py)
    }

    fn __repr__(&self) -> String {
        format!("Printer(id={:?})", self.id.to_string())
    }
}

impl PyPrinter {
    fn options(&self, py: Python<'_>, options_json: &str) -> PyResult<PrintOptions> {
        let mut options: PrintOptions =
            parse_json(options_json, ErrorCode::EInvalidDocument, "print options")
                .map_err(|error| reyin_pyerr(py, error))?;
        if options.media_size.is_none() && self.inner.simulator {
            options.media_size = Some(reyin::MediaSize {
                width: Um::from_mm(50),
                length: Some(Um::from_mm(40)),
            });
        }
        Ok(options)
    }
}

/// A submitted job.
#[pyclass(name = "Job")]
struct PyJob {
    inner: Arc<Inner>,
    id: JobId,
}

#[pymethods]
impl PyJob {
    #[getter]
    fn id(&self) -> String {
        self.id.to_string()
    }

    fn info(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let info = self.with_job(py, |job| Box::pin(async move { job.info().await }))?;
        job_info_dict(py, &info)
    }

    fn wait(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.wait_info(py)
    }

    fn cancel(&self, py: Python<'_>) -> PyResult<()> {
        self.with_job(py, |job| Box::pin(async move { job.cancel().await }))
    }

    fn hold(&self, py: Python<'_>) -> PyResult<()> {
        self.with_job(py, |job| Box::pin(async move { job.hold().await }))
    }

    fn release(&self, py: Python<'_>) -> PyResult<()> {
        self.with_job(py, |job| Box::pin(async move { job.release().await }))
    }

    #[pyo3(signature = (from_label=None, skip=false))]
    fn resume(&self, py: Python<'_>, from_label: Option<u32>, skip: bool) -> PyResult<()> {
        let from = resume_from(from_label, skip);
        self.with_job(py, move |job| {
            Box::pin(async move { job.resume(from).await })
        })
    }

    fn events(&self, py: Python<'_>) -> PyResult<PyEventStream> {
        self.inner.check_open(py)?;
        Ok(PyEventStream::new(Arc::clone(&self.inner), Some(self.id)))
    }

    fn __repr__(&self) -> String {
        format!("Job(id={:?})", self.id.to_string())
    }
}

impl PyJob {
    fn with_job<T, F>(&self, py: Python<'_>, operation: F) -> PyResult<T>
    where
        T: Send + 'static,
        F: FnOnce(
                reyin::Job,
            ) -> std::pin::Pin<
                Box<dyn std::future::Future<Output = Result<T, CoreError>> + Send>,
            > + Send
            + 'static,
    {
        self.inner.check_open(py)?;
        let inner = Arc::clone(&self.inner);
        let id = self.id;
        py.detach(move || {
            inner.runtime.block_on(async {
                let job = inner.manager.job(&id).await?;
                operation(job).await
            })
        })
        .map_err(|error| reyin_pyerr(py, error))
    }

    fn wait_info(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let info = self.with_job(py, |job| Box::pin(async move { job.wait().await }))?;
        job_info_dict(py, &info)
    }
}

/// A live event stream from the engine bus.
struct StreamShared {
    inner: Arc<Inner>,
    receiver: Mutex<Option<broadcast::Receiver<Event>>>,
    filter: Option<JobId>,
    closed: AtomicBool,
    lagged: AtomicBool,
}

impl StreamShared {
    /// Overflow is terminal: the receiver cannot recover the dropped events, so
    /// the stream closes and the Python layer surfaces the overflow to the caller.
    fn mark_lagged(&self) {
        self.lagged.store(true, Ordering::Release);
        self.closed.store(true, Ordering::Release);
    }

    /// Non-blocking receive: queued events are returned before any wait, so
    /// `recv(0.0)` and `try_recv()` observe them (see L1).
    fn try_recv(&self) -> Option<Event> {
        if self.closed.load(Ordering::Acquire) || self.inner.closed.load(Ordering::Acquire) {
            return None;
        }
        let mut guard = self
            .receiver
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let receiver = guard.as_mut()?;
        loop {
            match receiver.try_recv() {
                Ok(event) => {
                    let matches = self
                        .filter
                        .is_none_or(|wanted| event_job(&event) == Some(wanted));
                    if matches {
                        return Some(event);
                    }
                }
                Err(broadcast::error::TryRecvError::Empty) => return None,
                Err(broadcast::error::TryRecvError::Lagged(_)) => {
                    self.mark_lagged();
                    return None;
                }
                Err(broadcast::error::TryRecvError::Closed) => {
                    self.closed.store(true, Ordering::Release);
                    return None;
                }
            }
        }
    }

    fn recv(&self, timeout: Option<Duration>) -> Option<Event> {
        if let Some(event) = self.try_recv() {
            return Some(event);
        }
        let deadline = timeout.map(|limit| Instant::now() + limit);
        loop {
            if self.closed.load(Ordering::Acquire) || self.inner.closed.load(Ordering::Acquire) {
                return None;
            }
            let wait = match deadline {
                Some(deadline) => {
                    let now = Instant::now();
                    if now >= deadline {
                        return None;
                    }
                    (deadline - now).min(POLL)
                }
                None => POLL,
            };
            let mut guard = self
                .receiver
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let receiver = guard.as_mut()?;
            let outcome = self
                .inner
                .runtime
                .block_on(async { tokio::time::timeout(wait, receiver.recv()).await.ok() });
            drop(guard);
            match outcome {
                None => continue,
                Some(Ok(event)) => {
                    let matches = self
                        .filter
                        .is_none_or(|wanted| event_job(&event) == Some(wanted));
                    if matches {
                        return Some(event);
                    }
                }
                Some(Err(broadcast::error::RecvError::Lagged(_))) => {
                    self.mark_lagged();
                    return None;
                }
                Some(Err(broadcast::error::RecvError::Closed)) => {
                    self.closed.store(true, Ordering::Release);
                    return None;
                }
            }
        }
    }
}

/// An iterator over engine events; \`recv(None)\` blocks until one arrives.
#[pyclass(name = "EventStream")]
struct PyEventStream {
    shared: Arc<StreamShared>,
}

impl PyEventStream {
    fn new(inner: Arc<Inner>, filter: Option<JobId>) -> Self {
        let receiver = inner.manager.events();
        Self {
            shared: Arc::new(StreamShared {
                inner,
                receiver: Mutex::new(Some(receiver)),
                filter,
                closed: AtomicBool::new(false),
                lagged: AtomicBool::new(false),
            }),
        }
    }
}

#[pymethods]
impl PyEventStream {
    #[pyo3(signature = (timeout=None))]
    fn recv(&self, py: Python<'_>, timeout: Option<f64>) -> PyResult<Option<Py<PyAny>>> {
        let timeout = match timeout {
            Some(value) => Some(duration_seconds(py, value, "timeout")?),
            None => None,
        };
        let shared = Arc::clone(&self.shared);
        let event = py.detach(move || shared.recv(timeout));
        match event {
            Some(event) => Ok(Some(value_to_py(py, &event)?)),
            None => Ok(None),
        }
    }

    fn try_recv(&self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        let shared = Arc::clone(&self.shared);
        match py.detach(move || shared.try_recv()) {
            Some(event) => Ok(Some(value_to_py(py, &event)?)),
            None => Ok(None),
        }
    }

    #[getter]
    fn closed(&self) -> bool {
        self.shared.closed.load(Ordering::Acquire)
            || self.shared.inner.closed.load(Ordering::Acquire)
    }

    /// True when the stream closed because the receiver fell behind the bus.
    #[getter]
    fn lagged(&self) -> bool {
        self.shared.lagged.load(Ordering::Acquire)
    }

    fn close(&self) {
        self.shared.closed.store(true, Ordering::Release);
        let mut guard = self
            .shared
            .receiver
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.take();
    }

    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__(&self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        self.recv(py, None)
    }
}

impl Drop for PyEventStream {
    fn drop(&mut self) {
        self.close();
    }
}

/// Render a QR payload and report whether it fits the requested area.
#[pyfunction]
#[allow(clippy::too_many_arguments)]
#[pyo3(signature = (payload_json, area_width_dots, area_height_dots, dpi_x=203, dpi_y=203, ecc_min="M", min_module_um=None, version=None))]
fn qr_fit(
    py: Python<'_>,
    payload_json: &str,
    area_width_dots: u32,
    area_height_dots: u32,
    dpi_x: u16,
    dpi_y: u16,
    ecc_min: &str,
    min_module_um: Option<i32>,
    version: Option<u8>,
) -> PyResult<Py<PyAny>> {
    let value = qr_fit_value(
        payload_json,
        area_width_dots,
        area_height_dots,
        dpi_x,
        dpi_y,
        ecc_min,
        min_module_um,
        version,
    )
    .map_err(|error| reyin_pyerr(py, error))?;
    json_to_py(py, &value)
}

#[allow(clippy::too_many_arguments)]
fn qr_fit_value(
    payload_json: &str,
    area_width_dots: u32,
    area_height_dots: u32,
    dpi_x: u16,
    dpi_y: u16,
    ecc_min: &str,
    min_module_um: Option<i32>,
    version: Option<u8>,
) -> Result<Json, CoreError> {
    if dpi_x == 0 || dpi_y == 0 {
        return Err(CoreError::new(
            ErrorCode::EInvalidDocument,
            "dpi must be positive",
        ));
    }
    let payload: reyin::qr::Payload =
        parse_json(payload_json, ErrorCode::EInvalidDocument, "QR payload")?;
    let issues: Vec<Json> = payload
        .validate()
        .iter()
        .filter(|issue| issue.severity == reyin::qr::Severity::Error)
        .map(|issue| {
            serde_json::json!({
                "field": issue.field,
                "message": issue.message,
            })
        })
        .collect();
    if !issues.is_empty() {
        let details = issues
            .iter()
            .map(|issue| {
                format!(
                    "{}: {}",
                    issue
                        .get("field")
                        .and_then(Json::as_str)
                        .unwrap_or("payload"),
                    issue
                        .get("message")
                        .and_then(Json::as_str)
                        .unwrap_or("invalid")
                )
            })
            .collect::<Vec<_>>()
            .join("; ");
        return Err(CoreError::new(
            ErrorCode::EInvalidDocument,
            format!("invalid QR payload: {details}"),
        ));
    }
    let encoded = payload.encode().map_err(CoreError::from)?;
    if let Some(version) = version
        && !(1..=40).contains(&version)
    {
        return Err(CoreError::new(
            ErrorCode::EInvalidDocument,
            "QR version must be within 1..=40",
        ));
    }
    let mut request = FitRequest::new(
        encoded,
        (reyin::Dots(area_width_dots), reyin::Dots(area_height_dots)),
        reyin::Dpi { x: dpi_x, y: dpi_y },
    );
    request.ecc_min = parse_ecc(ecc_min)?;
    request.structured = Some(payload);
    if let Some(min_module) = min_module_um {
        if min_module <= 0 {
            return Err(CoreError::new(
                ErrorCode::EInvalidDocument,
                "minimum module size must be positive",
            ));
        }
        request.min_module = Um(min_module);
    }
    request.version = version;
    Ok(fit_result_value(&reyin::qr::fit(&request)))
}

fn parse_ecc(value: &str) -> Result<Ecc, CoreError> {
    match value.to_ascii_uppercase().as_str() {
        "L" => Ok(Ecc::L),
        "M" => Ok(Ecc::M),
        "Q" => Ok(Ecc::Q),
        "H" => Ok(Ecc::H),
        other => Err(CoreError::new(
            ErrorCode::EInvalidDocument,
            format!("unknown ECC level: {other}"),
        )),
    }
}

fn fit_result_value(result: &FitResult) -> Json {
    match result {
        FitResult::Fits {
            version,
            ecc,
            module_dots,
            module_um,
            size,
            ..
        } => serde_json::json!({
            "result": "fits",
            "version": version,
            "ecc": format!("{ecc:?}"),
            "module_dots": module_dots,
            "module_um": module_um.0,
            "size_um": size.0,
        }),
        FitResult::FitsOnlyAtL { suggestions } => serde_json::json!({
            "result": "fits_only_at_l",
            "suggestions": suggestions.iter().map(suggestion_value).collect::<Vec<_>>(),
        }),
        FitResult::TooLarge {
            bytes_over,
            suggestions,
        } => serde_json::json!({
            "result": "too_large",
            "bytes_over": bytes_over,
            "suggestions": suggestions.iter().map(suggestion_value).collect::<Vec<_>>(),
        }),
    }
}

fn suggestion_value(suggestion: &Suggestion) -> Json {
    match suggestion {
        Suggestion::ShorterFormat(format) => serde_json::json!({
            "kind": "shorter-format",
            "format": format,
        }),
        Suggestion::DropFields(fields) => serde_json::json!({
            "kind": "drop-fields",
            "fields": fields,
        }),
        Suggestion::LargerArea { min_side } => serde_json::json!({
            "kind": "larger-area",
            "min_side_um": min_side.0,
        }),
        Suggestion::HigherDpi(dpi) => serde_json::json!({
            "kind": "higher-dpi",
            "dpi": dpi,
        }),
    }
}

/// Render a QR payload as SVG.
#[pyfunction]
#[pyo3(signature = (payload_json, module_px=8.0, quiet=4))]
fn qr_to_svg(py: Python<'_>, payload_json: &str, module_px: f32, quiet: u8) -> PyResult<String> {
    let (matrix, _) = qr_matrix(payload_json).map_err(|error| reyin_pyerr(py, error))?;
    Ok(reyin::qr::to_svg(&matrix, module_px, quiet))
}

/// Render a QR payload as a PNG image.
#[pyfunction]
#[pyo3(signature = (payload_json, dpi=203, module_um=330))]
fn qr_to_png(py: Python<'_>, payload_json: &str, dpi: u16, module_um: i32) -> PyResult<Py<PyAny>> {
    let (matrix, _) = qr_matrix(payload_json).map_err(|error| reyin_pyerr(py, error))?;
    let png = reyin::qr::to_png(&matrix, dpi, Um(module_um))
        .map_err(|error| reyin_pyerr(py, CoreError::from(error)))?;
    Ok(PyBytes::new(py, &png).into_any().unbind())
}

fn qr_matrix(payload_json: &str) -> Result<(reyin::qr::QrMatrix, reyin::qr::Payload), CoreError> {
    let payload: reyin::qr::Payload =
        parse_json(payload_json, ErrorCode::EInvalidDocument, "QR payload")?;
    let issues: Vec<String> = payload
        .validate()
        .into_iter()
        .filter(|issue| issue.severity == reyin::qr::Severity::Error)
        .map(|issue| format!("{}: {}", issue.field, issue.message))
        .collect();
    if !issues.is_empty() {
        return Err(CoreError::new(
            ErrorCode::EInvalidDocument,
            format!("invalid QR payload: {}", issues.join("; ")),
        ));
    }
    let encoded = payload.encode().map_err(CoreError::from)?;
    let request = FitRequest::new(
        encoded,
        (reyin::Dots(1_000_000), reyin::Dots(1_000_000)),
        reyin::Dpi::square(203),
    );
    match reyin::qr::fit(&request) {
        FitResult::Fits { symbol, .. } => Ok((symbol, payload)),
        FitResult::FitsOnlyAtL { .. } | FitResult::TooLarge { .. } => Err(CoreError::new(
            ErrorCode::EQrDoesNotFit,
            "QR payload does not fit a symbol at any error correction level",
        )),
    }
}

/// The native module.
#[pymodule]
fn _native(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    m.add("ReyinError", m.py().get_type::<ReyinError>())?;
    m.add_class::<PyDocument>()?;
    m.add_class::<PyManager>()?;
    m.add_class::<PyPrinter>()?;
    m.add_class::<PyJob>()?;
    m.add_class::<PyEventStream>()?;
    m.add_function(wrap_pyfunction!(qr_fit, m)?)?;
    m.add_function(wrap_pyfunction!(qr_to_svg, m)?)?;
    m.add_function(wrap_pyfunction!(qr_to_png, m)?)?;
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn insecure_channel_code_passes_through_unchanged() {
        // `reyin_pyerr` sets `code` from `ErrorCode::as_str()`; the Python package keeps no
        // second code list, so the stable string is the whole mapping.
        assert_eq!(ErrorCode::EInsecureChannel.as_str(), "E_INSECURE_CHANNEL");
    }

    #[test]
    fn document_format_names_are_parsed() {
        assert_eq!(parse_format("png").expect("png"), DocumentFormat::Png);
        assert_eq!(parse_format("jpeg").expect("jpeg"), DocumentFormat::Jpeg);
        assert_eq!(parse_format("jpg").expect("jpg"), DocumentFormat::Jpeg);
        assert_eq!(parse_format("pdf").expect("pdf"), DocumentFormat::Pdf);
        assert_eq!(
            parse_format("pwg-raster").expect("pwg"),
            DocumentFormat::PwgRaster
        );
        assert_eq!(parse_format("urf").expect("urf"), DocumentFormat::Urf);
        assert_eq!(
            parse_format("gif").expect_err("gif is not supported").code,
            ErrorCode::EUnsupportedFormat
        );
    }

    #[test]
    fn raw_languages_are_parsed_with_an_open_escape_hatch() {
        assert_eq!(parse_language("zpl"), Language::Zpl);
        assert_eq!(parse_language("esc/pos"), Language::EscPos);
        assert_eq!(parse_language("escpos"), Language::EscPos);
        assert_eq!(parse_language("dymo"), Language::DymoLw);
        assert_eq!(
            parse_language("custom"),
            Language::Other("custom".to_string())
        );
    }

    #[test]
    fn job_state_names_round_trip() {
        for name in [
            "pending",
            "processing",
            "paused",
            "reconnecting",
            "held",
            "completed",
            "canceled",
            "failed",
        ] {
            let state = state_from_name(name).expect("known state");
            assert_eq!(state_name(state), name);
        }
        assert_eq!(
            state_from_name("bogus").expect_err("unknown state").code,
            ErrorCode::EInvalidDocument
        );
    }

    #[test]
    fn resume_choices_map_from_python_arguments() {
        assert!(matches!(resume_from(None, true), ResumeFrom::Skip));
        assert!(matches!(resume_from(Some(3), false), ResumeFrom::Label(3)));
        assert!(matches!(
            resume_from(None, false),
            ResumeFrom::FirstUnconfirmed
        ));
    }

    #[test]
    fn events_are_attributed_to_jobs_only_when_they_refer_to_one() {
        let job = JobId::new();
        let completed = Event::JobCompleted { job };
        assert_eq!(event_job(&completed), Some(job));
        let added = Event::PrinterAdded {
            id: PrinterId("usb:printer".to_string()),
        };
        assert_eq!(event_job(&added), None);
    }

    #[test]
    fn qr_fit_reports_a_fit_and_its_suggestions() {
        let fitted = qr_fit_value(
            r#"{"format":"text","text":"hello"}"#,
            1_000,
            1_000,
            203,
            203,
            "M",
            None,
            None,
        )
        .expect("a short text fits");
        assert_eq!(fitted["result"], "fits");
        assert!(fitted["version"].as_u64().is_some());
        assert!(fitted["module_dots"].as_u64().is_some());

        let payload = format!(r#"{{"format":"text","text":"{}"}}"#, "x".repeat(200));
        let constrained = qr_fit_value(&payload, 120, 120, 203, 203, "M", None, None)
            .expect("a fit result, even if it needs suggestions");
        // A tight area now falls back to level L; if even that does not fit, the
        // result is too_large and carries suggestions.
        match constrained["result"].as_str() {
            Some("fits") => assert_eq!(constrained["ecc"], "L"),
            Some("too_large") => assert!(
                !constrained["suggestions"]
                    .as_array()
                    .expect("suggestions")
                    .is_empty()
            ),
            other => panic!("unexpected result {other:?}"),
        }
    }

    #[test]
    fn qr_fit_rejects_bad_arguments_and_invalid_payloads() {
        assert_eq!(
            qr_fit_value(
                r#"{"format":"text","text":"hello"}"#,
                130,
                130,
                0,
                203,
                "M",
                None,
                None,
            )
            .expect_err("zero dpi")
            .code,
            ErrorCode::EInvalidDocument
        );
        assert_eq!(
            qr_fit_value(
                r#"{"format":"text","text":"hello"}"#,
                130,
                130,
                203,
                203,
                "M",
                None,
                Some(0),
            )
            .expect_err("version out of range")
            .code,
            ErrorCode::EInvalidDocument
        );
        // Level L is allowed (smallest symbol); the result reports it.
        let low = qr_fit_value(
            r#"{"format":"text","text":"hello"}"#,
            130,
            130,
            203,
            203,
            "L",
            None,
            None,
        )
        .expect("ECC L is accepted");
        assert_eq!(low["result"], "fits");
        assert_eq!(low["ecc"], "L");
        assert_eq!(
            qr_fit_value(
                r#"{"format":"wifi","ssid":"Office","security":"wpa","hidden":false}"#,
                130,
                130,
                203,
                203,
                "M",
                None,
                None,
            )
            .expect_err("a WPA network needs a password")
            .code,
            ErrorCode::EInvalidDocument
        );
    }

    #[test]
    fn suggestion_values_are_stable_json() {
        assert_eq!(
            suggestion_value(&Suggestion::HigherDpi(300))["kind"],
            "higher-dpi"
        );
        assert_eq!(
            suggestion_value(&Suggestion::LargerArea {
                min_side: Um(30_000)
            })["min_side_um"],
            30_000
        );
        assert_eq!(
            suggestion_value(&Suggestion::ShorterFormat("mecard"))["format"],
            "mecard"
        );
    }
}
