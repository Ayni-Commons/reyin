//! Method dispatcher for the Dart boundary.
//!
//! Every public Dart operation maps to one method name and a JSON object; results are
//! JSON with model wire shapes (camelCase, kebab-case enumerations, rasters as
//! base64). Pure, fast operations are served synchronously; printing, discovery,
//! rendering and network work runs on the manager runtime and completes through the
//! Dart callback.

use std::sync::{Arc, PoisonError};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Map, Value, json};

use reyin::JobFilter;
use reyin::capabilities::{Capabilities, Features, IntRange};
use reyin::document::{Document, DocumentFormat, Language};
use reyin::geometry::Rotation;
use reyin::ids::{JobId, PrinterId};
use reyin::media::{DpiChoice, MediaProfile};
use reyin::options::{LabelMode, MediaTracking, PrintMethod};

use crate::bridge::ManagerState;
use crate::error::{GlueError, GlueResult};
use crate::syncapi;
use crate::wire;

const MAX_RECORDS: usize = 1000;
const MAX_SECRETS: usize = 64;
const MAX_TITLE_BYTES: usize = 4096;

/// A running IPP server owned by one manager.
pub struct IppHandle {
    /// The bound server.
    pub server: reyin::ipp::IppServer,
}

/// Dispatch one synchronous (non-blocking) method.
pub fn call_sync(
    state: &Arc<ManagerState>,
    method: &str,
    args: &Map<String, Value>,
) -> GlueResult<Value> {
    match method {
        // The editor contract exposes activeMedia synchronously; the journal read is
        // short, so the runtime task is joined here.
        "printerActiveMedia" => {
            let id = printer_id(text(args, "printer")?)?;
            let roll = roll(opt_text(args, "roll")?.unwrap_or("main"))?;
            let core = state.core()?;
            let media = block_on_state(state, async move {
                let printer = core.printer(&id).await.map_err(GlueError::from)?;
                Ok::<_, GlueError>(printer.active_media(roll).await)
            })?;
            match media {
                Some(media) => wire::to_value(&media),
                None => Ok(Value::Null),
            }
        }
        "templatesCheck" => {
            let template: reyin::LabelDocument = typed(required(args, "template")?, "template")?;
            let engine = reyin::templates::Engine::new();
            wire::to_value(&engine.check(&template))
        }
        "templatesForm" => {
            let template: reyin::LabelDocument = typed(required(args, "template")?, "template")?;
            let engine = reyin::templates::Engine::new();
            wire::to_value(&engine.form(&template))
        }
        "templatesBuiltins" => {
            let mut out = Vec::new();
            for info in reyin::templates::builtin::list() {
                out.push(template_info_json(info));
            }
            Ok(Value::Array(out))
        }
        "templatesBuiltin" => {
            let id = text(args, "id")?;
            let document = reyin::templates::builtin::get(id).ok_or_else(|| {
                GlueError::new("E_PROFILE_NOT_FOUND", "no such built-in template")
            })?;
            wire::to_value(&document)
        }
        "qrValidate" => {
            let payload: reyin::qr::Payload = typed(required(args, "payload")?, "QR payload")?;
            wire::to_value(&payload.validate())
        }
        "qrParse" => {
            let text_value = text(args, "text")?;
            if text_value.len() > 64 * 1024 {
                return Err(GlueError::new(
                    "E_DOCUMENT_TOO_LARGE",
                    "QR text exceeds 64 KiB",
                ));
            }
            match reyin::qr::Payload::parse(text_value) {
                Some(payload) => wire::to_value(&payload),
                None => Ok(Value::Null),
            }
        }
        "qrFit" | "qrBestFit" => {
            let request = fit_request(args)?;
            let prefer = args
                .get("preferHigherEcc")
                .and_then(Value::as_bool)
                .unwrap_or(method == "qrBestFit");
            let result = if method == "qrFit" {
                reyin::qr::fit(&request)
            } else {
                reyin::qr::best_fit(&request, prefer)
            };
            Ok(fit_result_json(&result))
        }
        "qrSvg" => {
            let encoded = encoded_from_args(args)?;
            let ecc = qr_ecc(opt_text(args, "ecc")?.unwrap_or("m"))?;
            let module_px = args.get("modulePx").and_then(Value::as_f64).unwrap_or(4.0);
            if !module_px.is_finite() || module_px <= 0.0 || module_px > 512.0 {
                return Err(GlueError::invalid("modulePx"));
            }
            let quiet = args
                .get("quiet")
                .and_then(Value::as_u64)
                .unwrap_or(4)
                .min(64) as u8;
            let symbol = qr_symbol(encoded, ecc)?;
            Ok(json!(reyin::qr::to_svg(&symbol, module_px as f32, quiet)))
        }
        "qrPng" => {
            let encoded = encoded_from_args(args)?;
            let ecc = qr_ecc(opt_text(args, "ecc")?.unwrap_or("m"))?;
            let dpi = args
                .get("dpi")
                .and_then(Value::as_u64)
                .and_then(|value| u16::try_from(value).ok())
                .filter(|value| *value > 0)
                .ok_or_else(|| GlueError::invalid("dpi"))?;
            let module_mm = args
                .get("moduleMm")
                .and_then(Value::as_f64)
                .ok_or_else(|| GlueError::invalid("moduleMm"))?;
            if !module_mm.is_finite() || module_mm <= 0.0 || module_mm > 10_000.0 {
                return Err(GlueError::invalid("moduleMm"));
            }
            let module = reyin::Um((module_mm * 1000.0).round() as i32);
            let symbol = qr_symbol(encoded, ecc)?;
            let png = reyin::qr::to_png(&symbol, dpi, module)?;
            Ok(json!({"png": wire::b64_encode(&png)}))
        }
        "syncItems" => {
            let handle = syncapi::handle(state)?;
            let kind = match opt_text(args, "kind")? {
                Some(text) => Some(syncapi::parse_kind(text)?),
                None => None,
            };
            Ok(handle.items(kind))
        }
        "syncPendingJoins" => {
            let handle = syncapi::handle(state)?;
            Ok(handle.pending_joins())
        }
        "syncSkippedItems" => {
            let handle = syncapi::handle(state)?;
            Ok(handle.skipped_items())
        }
        "syncHistory" => {
            let handle = syncapi::handle(state)?;
            handle.history(text(args, "id")?)
        }
        "syncDirectory" => {
            let handle = syncapi::handle(state)?;
            handle.directory()
        }
        "syncVerificationCode" => Ok(json!(syncapi::verification_code(state))),
        "syncInfo" => {
            let handle = syncapi::handle(state)?;
            Ok(handle.info())
        }
        _ => Err(GlueError::unsupported("this method")),
    }
}

/// Dispatch one asynchronous (potentially blocking) method.
pub async fn call_async(
    state: &Arc<ManagerState>,
    method: &str,
    args: &Map<String, Value>,
) -> GlueResult<Value> {
    match method {
        "discover" => {
            let timeout_ms = args
                .get("timeoutMs")
                .and_then(Value::as_u64)
                .unwrap_or(5_000)
                .clamp(1, 300_000);
            let core = state.core()?;
            let printers = core
                .discover(Duration::from_millis(timeout_ms))
                .await
                .map_err(GlueError::from)?;
            Ok(Value::Array(
                printers.iter().map(printer_info_json).collect(),
            ))
        }
        "printer" => {
            async {
                let id = printer_id(text(args, "id")?)?;
                let core = state.core()?;
                let printer = core.printer(&id).await.map_err(GlueError::from)?;
                let info = printer.info().await.map_err(GlueError::from)?;
                let capabilities = printer.capabilities().await.map_err(GlueError::from)?;
                Ok(json!({
                    "info": printer_info_json(&info),
                    "capabilities": wire::to_value(&capabilities)?,
                }))
            }
            .await
        }
        "printerStatus" => {
            async {
                let printer = printer(state, args).await?;
                let status = printer.status().await.map_err(GlueError::from)?;
                wire::to_value(&status)
            }
            .await
        }
        "printerCapabilities" => {
            async {
                let printer = printer(state, args).await?;
                let capabilities = printer.capabilities().await.map_err(GlueError::from)?;
                wire::to_value(&capabilities)
            }
            .await
        }
        "printerInfo" => {
            async {
                let printer = printer(state, args).await?;
                let info = printer.info().await.map_err(GlueError::from)?;
                Ok(printer_info_json(&info))
            }
            .await
        }
        "printerActiveMedia" => {
            async {
                let printer = printer(state, args).await?;
                let roll = roll(opt_text(args, "roll")?.unwrap_or("main"))?;
                match printer.active_media(roll).await {
                    Some(media) => wire::to_value(&media),
                    None => Ok(Value::Null),
                }
            }
            .await
        }
        "printerApplySettings" => {
            async {
                let printer = printer(state, args).await?;
                let options: reyin::PrintOptions =
                    typed(required(args, "options")?, "print options")?;
                printer
                    .apply_settings(&options)
                    .await
                    .map_err(GlueError::from)?;
                Ok(Value::Null)
            }
            .await
        }
        "printerSetMedia" => {
            async {
                let printer = printer(state, args).await?;
                let roll = roll(text(args, "roll")?)?;
                let media: MediaProfile = typed(required(args, "media")?, "media profile")?;
                printer
                    .set_media(roll, media)
                    .await
                    .map_err(GlueError::from)?;
                Ok(Value::Null)
            }
            .await
        }
        "printerCalibrate" => {
            async {
                let printer = printer(state, args).await?;
                let measured = printer.calibrate().await.map_err(GlueError::from)?;
                Ok(json!({"measuredLength": measured.map(|um| um.0)}))
            }
            .await
        }
        "printerIdentify" => {
            async {
                let printer = printer(state, args).await?;
                printer.identify().await.map_err(GlueError::from)?;
                Ok(Value::Null)
            }
            .await
        }
        "submit" => {
            async {
                let printer = printer(state, args).await?;
                let (document, mut contains_secrets) = document_from(args)?;
                let options: reyin::PrintOptions = match args.get("options") {
                    None | Some(Value::Null) => reyin::PrintOptions::default(),
                    Some(value) => typed(value, "print options")?,
                };
                let title = match args.get("title") {
                    None | Some(Value::Null) => String::new(),
                    Some(value) => value
                        .as_str()
                        .ok_or_else(|| GlueError::invalid("title"))?
                        .to_string(),
                };
                if title.len() > MAX_TITLE_BYTES {
                    return Err(GlueError::new(
                        "E_DOCUMENT_TOO_LARGE",
                        "job title exceeds 4096 bytes",
                    ));
                }
                contains_secrets |= args
                    .get("document")
                    .and_then(|value| value.get("secrets"))
                    .and_then(Value::as_object)
                    .is_some_and(|secrets| !secrets.is_empty());
                let request = reyin::SubmitRequest {
                    document,
                    options,
                    title,
                    origin: reyin::JobOrigin::Api,
                    hold: false,
                    reprint_safe: args
                        .get("reprintSafe")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                    contains_secrets,
                    render_time: None,
                    untrusted_values: false,
                    value_source: Default::default(),
                };
                let job = printer
                    .submit_with(request)
                    .await
                    .map_err(GlueError::from)?;
                Ok(json!({"jobId": job.id().to_string()}))
            }
            .await
        }
        "jobs" => {
            async {
                let core = state.core()?;
                let filter = job_filter(args.get("filter"))?;
                let jobs = core.jobs(filter).await.map_err(GlueError::from)?;
                Ok(Value::Array(jobs.iter().map(job_info_json).collect()))
            }
            .await
        }
        "jobInfo" => {
            async {
                let core = state.core()?;
                let id = job_id(text(args, "id")?)?;
                let job = core.job(&id).await.map_err(GlueError::from)?;
                let info = job.info().await.map_err(GlueError::from)?;
                Ok(job_info_json(&info))
            }
            .await
        }
        "jobWait" => {
            async {
                let core = state.core()?;
                let id = job_id(text(args, "id")?)?;
                let job = core.job(&id).await.map_err(GlueError::from)?;
                let info = job.wait().await.map_err(GlueError::from)?;
                Ok(job_info_json(&info))
            }
            .await
        }
        "jobCancel" => {
            async {
                let core = state.core()?;
                let id = job_id(text(args, "id")?)?;
                let job = core.job(&id).await.map_err(GlueError::from)?;
                job.cancel().await.map_err(GlueError::from)?;
                Ok(Value::Null)
            }
            .await
        }
        "jobHold" => {
            async {
                let core = state.core()?;
                let id = job_id(text(args, "id")?)?;
                let job = core.job(&id).await.map_err(GlueError::from)?;
                job.hold().await.map_err(GlueError::from)?;
                Ok(Value::Null)
            }
            .await
        }
        "jobRelease" => {
            async {
                let core = state.core()?;
                let id = job_id(text(args, "id")?)?;
                let job = core.job(&id).await.map_err(GlueError::from)?;
                job.release().await.map_err(GlueError::from)?;
                Ok(Value::Null)
            }
            .await
        }
        "jobResume" => {
            async {
                let core = state.core()?;
                let id = job_id(text(args, "id")?)?;
                let job = core.job(&id).await.map_err(GlueError::from)?;
                let from = resume_from(args.get("from"))?;
                job.resume(from).await.map_err(GlueError::from)?;
                Ok(Value::Null)
            }
            .await
        }
        "layoutPreview" => layout_preview(state, args).await,
        "templatesResolve" => {
            let template: reyin::LabelDocument = typed(required(args, "template")?, "template")?;
            let mut records = records_from(args.get("records"))?;
            let secrets = secrets_from(args.get("secrets"))?;
            let contains_secrets = !secrets.is_empty();
            merge_secret_records(&mut records, &secrets);
            let mut context = reyin::templates::RenderContext::fixed();
            let engine = reyin::templates::Engine::new();
            let outcome = engine
                .resolve(&template, &records, &mut context)
                .map_err(GlueError::from)?;
            let mut labels = Vec::with_capacity(outcome.labels.len());
            for label in &outcome.labels {
                labels.push(wire::to_value(&label.document)?);
            }
            let counters_used: Vec<Value> = outcome
                .counters_used
                .iter()
                .map(|(name, value)| json!([name, value]))
                .collect();
            Ok(json!({
                "labels": labels,
                "countersUsed": counters_used,
                "countersNext": outcome.counters_next,
                "containsSecrets": outcome.contains_secrets || contains_secrets,
            }))
        }
        "templatesImportTable" => {
            let file_name = text(args, "fileName")?;
            let sheet = opt_text(args, "sheet")?;
            let bytes = wire::b64_decode(text(args, "data")?, "table bytes")?;
            import_table(file_name, sheet, bytes)
        }
        "qrVerify" => qr_verify(state, args).await,
        "ippStart" => ipp_start(state, args).await,
        "ippQueues" => {
            let guard = state.ipp.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(handle) = guard.as_ref() else {
                return Err(GlueError::new(
                    "E_UNSUPPORTED_OPTION",
                    "no IPP server is running",
                ));
            };
            Ok(json!({
                "queues": handle.server.queues().iter().map(queue_info_json).collect::<Vec<_>>(),
                "addrs": handle.server.addrs().iter().map(ToString::to_string).collect::<Vec<_>>(),
            }))
        }
        "ippSetShared" => {
            let printer_id = text(args, "printerId")?.to_string();
            let shared = args
                .get("shared")
                .and_then(Value::as_bool)
                .ok_or_else(|| GlueError::invalid("shared"))?;
            let handle = state
                .ipp
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            let Some(handle) = handle else {
                return Err(GlueError::new(
                    "E_UNSUPPORTED_OPTION",
                    "no IPP server is running",
                ));
            };
            let result = handle.server.set_shared(&printer_id, shared).await;
            *state.ipp.lock().unwrap_or_else(PoisonError::into_inner) = Some(handle);
            result.map_err(GlueError::from)?;
            Ok(Value::Null)
        }
        "ippStop" => {
            let handle = state
                .ipp
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            if let Some(handle) = handle {
                handle.server.stop().await.map_err(GlueError::from)?;
            }
            Ok(Value::Null)
        }
        "syncConnect" => {
            let hub = text(args, "hub")?;
            syncapi::connect(state, hub).await
        }
        "syncPair" => {
            let uri = text(args, "pairingUri")?;
            syncapi::pair(state, uri).await
        }
        "syncOffer" => {
            let handle = syncapi::handle(state)?;
            let uri = handle.create_offer().await?;
            Ok(json!({"uri": uri}))
        }
        "syncApproveJoin" => {
            let handle = syncapi::handle(state)?;
            handle.approve(text(args, "device")?).await?;
            Ok(Value::Null)
        }
        "syncRejectJoin" => {
            let handle = syncapi::handle(state)?;
            handle.reject(text(args, "device")?)?;
            Ok(Value::Null)
        }
        "syncRevokeDevice" => {
            let handle = syncapi::handle(state)?;
            handle.revoke(text(args, "deviceId")?).await?;
            Ok(Value::Null)
        }
        "syncGet" => {
            let handle = syncapi::handle(state)?;
            let kind = syncapi::parse_kind(text(args, "kind")?)?;
            handle.get(kind, text(args, "id")?)
        }
        "syncPut" => {
            let handle = syncapi::handle(state)?;
            let kind = syncapi::parse_kind(text(args, "kind")?)?;
            let value = required(args, "item")?.clone();
            let id = match opt_text(args, "id")? {
                Some(id) => id.to_string(),
                None => syncapi::item_id_from_item(&value)?,
            };
            handle.put(kind, &id, value).await?;
            Ok(Value::Null)
        }
        "syncRestore" => {
            let handle = syncapi::handle(state)?;
            handle
                .restore(text(args, "id")?, text(args, "revisionId")?)
                .await?;
            Ok(Value::Null)
        }
        _ => Err(GlueError::unsupported("this method")),
    }
}

/// Run one short operation on the manager runtime and wait for its result.
///
/// Used by synchronous contract methods; the wait is bounded so a stalled core
/// cannot hang the Dart isolate.
fn block_on_state<T: Send + 'static>(
    state: &Arc<ManagerState>,
    future: impl std::future::Future<Output = GlueResult<T>> + Send + 'static,
) -> GlueResult<T> {
    let (sender, receiver) = std::sync::mpsc::sync_channel(1);
    state.spawn(async move {
        let _ = sender.send(future.await);
    });
    receiver
        .recv_timeout(Duration::from_secs(30))
        .map_err(|_| GlueError::busy("operation timed out"))?
}

fn typed<T: serde::de::DeserializeOwned>(value: &Value, what: &str) -> GlueResult<T> {
    wire::from_value(value.clone(), what)
}

fn required<'a>(args: &'a Map<String, Value>, name: &str) -> GlueResult<&'a Value> {
    args.get(name)
        .ok_or_else(|| GlueError::new("E_INVALID_DOCUMENT", format!("missing argument {name}")))
}

fn text<'a>(args: &'a Map<String, Value>, name: &str) -> GlueResult<&'a str> {
    required(args, name)?.as_str().ok_or_else(|| {
        GlueError::new(
            "E_INVALID_DOCUMENT",
            format!("argument {name} must be text"),
        )
    })
}

fn opt_text<'a>(args: &'a Map<String, Value>, name: &str) -> GlueResult<Option<&'a str>> {
    match args.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value.as_str().map(Some).ok_or_else(|| {
            GlueError::new(
                "E_INVALID_DOCUMENT",
                format!("argument {name} must be text"),
            )
        }),
    }
}

fn printer_id(value: &str) -> GlueResult<PrinterId> {
    if value.is_empty() || value.len() > 4096 || value.contains('\0') {
        return Err(GlueError::invalid("printer id"));
    }
    Ok(PrinterId(value.to_string()))
}

fn job_id(value: &str) -> GlueResult<JobId> {
    serde_json::from_value(Value::String(value.to_string()))
        .map_err(|_| GlueError::invalid("job id"))
}

fn roll(value: &str) -> GlueResult<reyin::Roll> {
    match value {
        "main" => Ok(reyin::Roll::Main),
        "auto" => Ok(reyin::Roll::Auto),
        other => other
            .strip_prefix("index-")
            .and_then(|index| index.parse::<u8>().ok())
            .map(reyin::Roll::Index)
            .ok_or_else(|| GlueError::invalid("roll")),
    }
}

fn resume_from(value: Option<&Value>) -> GlueResult<reyin::ResumeFrom> {
    let Some(value) = value else {
        return Err(GlueError::invalid("resume request"));
    };
    if let Some(text) = value.as_str() {
        return match text {
            "first-unconfirmed" => Ok(reyin::ResumeFrom::FirstUnconfirmed),
            "skip" => Ok(reyin::ResumeFrom::Skip),
            _ => Err(GlueError::invalid("resume request")),
        };
    }
    let label = value
        .get("label")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .filter(|value| *value > 0)
        .ok_or_else(|| GlueError::invalid("resume request"))?;
    Ok(reyin::ResumeFrom::Label(label))
}

async fn printer(
    state: &Arc<ManagerState>,
    args: &Map<String, Value>,
) -> GlueResult<reyin::Printer> {
    let id = printer_id(text(args, "printer")?)?;
    let core = state.core()?;
    core.printer(&id).await.map_err(GlueError::from)
}

fn printer_info_json(info: &reyin::PrinterInfo) -> Value {
    json!({
        "id": info.id.0,
        "name": info.name,
        "profileId": info.profile_id,
        "address": wire::to_value(&info.address).unwrap_or(Value::Null),
        "state": wire::to_value(&info.state).unwrap_or(Value::Null),
        "needsSetup": info.needs_setup,
        "lastSeen": info.last_seen.map(wire::rfc3339),
    })
}

fn job_info_json(info: &reyin::JobInfo) -> Value {
    json!({
        "id": info.id.to_string(),
        "printer": info.printer.0,
        "state": wire::to_value(&info.state).unwrap_or(Value::Null),
        "pauseReason": info
            .pause_reason
            .as_ref()
            .and_then(|reason| wire::to_value(reason).ok()),
        "title": info.title,
        "origin": wire::to_value(&info.origin).unwrap_or(Value::Null),
        "labelsTotal": info.labels_total,
        "labelsSent": info.labels_sent,
        "labelsConfirmed": info.labels_confirmed,
        "error": info.error.map(|code| code.as_str()),
        "created": wire::rfc3339(info.created),
        "updated": wire::rfc3339(info.updated),
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct JobFilterArgs {
    #[serde(default)]
    printer: Option<String>,
    #[serde(default)]
    states: Vec<reyin::JobState>,
    #[serde(default)]
    limit: Option<u32>,
    #[serde(default)]
    before: Option<String>,
}

fn job_filter(value: Option<&Value>) -> GlueResult<JobFilter> {
    let parsed: JobFilterArgs = match value {
        None | Some(Value::Null) => JobFilterArgs {
            printer: None,
            states: Vec::new(),
            limit: None,
            before: None,
        },
        Some(value) => typed(value, "job filter")?,
    };
    let limit = parsed.limit.unwrap_or(256);
    if limit == 0 || limit > 256 {
        return Err(GlueError::invalid("job filter limit"));
    }
    if parsed.states.len() > 16 {
        return Err(GlueError::invalid("job filter states"));
    }
    Ok(JobFilter {
        printer: parsed.printer.map(PrinterId),
        states: parsed.states,
        limit,
        before: parsed.before.as_deref().map(job_id).transpose()?,
    })
}

fn document_format(text: &str) -> GlueResult<DocumentFormat> {
    match text {
        "png" => Ok(DocumentFormat::Png),
        "jpeg" => Ok(DocumentFormat::Jpeg),
        "pdf" => Ok(DocumentFormat::Pdf),
        "pwg-raster" => Ok(DocumentFormat::PwgRaster),
        "urf" => Ok(DocumentFormat::Urf),
        // The editor contract exposes zpl/raw byte formats. Raw commands carry no
        // language field, so the binding documents that they are ZPL commands.
        "zpl" | "raw" => Ok(DocumentFormat::Raw(Language::Zpl)),
        _ => Err(GlueError::new(
            "E_UNSUPPORTED_FORMAT",
            "unsupported document format",
        )),
    }
}

fn document_from(args: &Map<String, Value>) -> GlueResult<(Document, bool)> {
    let document = required(args, "document")?;
    if let Some(label) = document.get("label") {
        let label: reyin::LabelDocument = typed(label, "label document")?;
        let mut records = records_from(document.get("records"))?;
        let secrets = secrets_from(document.get("secrets"))?;
        let contains_secrets = !secrets.is_empty();
        merge_secret_records(&mut records, &secrets);
        return Ok((
            Document::Label {
                doc: Box::new(label),
                data: records,
            },
            contains_secrets,
        ));
    }
    let format_text = document
        .get("format")
        .and_then(Value::as_str)
        .ok_or_else(|| GlueError::invalid("document format"))?;
    let format = document_format(format_text)?;
    let data_text = document
        .get("data")
        .and_then(Value::as_str)
        .ok_or_else(|| GlueError::invalid("document bytes"))?;
    let data = wire::b64_decode(data_text, "document bytes")?;
    Ok((
        Document::Bytes {
            format,
            data: bytes::Bytes::from(data),
        },
        false,
    ))
}

fn records_from(value: Option<&Value>) -> GlueResult<Vec<reyin::templates::Record>> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let Some(items) = value.as_array() else {
        return Err(GlueError::invalid("records"));
    };
    if items.len() > MAX_RECORDS {
        return Err(GlueError::new(
            "E_DOCUMENT_TOO_LARGE",
            "too many merge records",
        ));
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let record = item
            .as_object()
            .cloned()
            .ok_or_else(|| GlueError::invalid("merge record"))?;
        out.push(record);
    }
    Ok(out)
}

fn secrets_from(value: Option<&Value>) -> GlueResult<Vec<(String, String)>> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let Some(entries) = value.as_object() else {
        return Err(GlueError::invalid("secrets"));
    };
    if entries.len() > MAX_SECRETS {
        return Err(GlueError::new(
            "E_DOCUMENT_TOO_LARGE",
            "too many secret values",
        ));
    }
    let mut out = Vec::with_capacity(entries.len());
    for (name, secret) in entries {
        if name.is_empty() || name.len() > 256 {
            return Err(GlueError::invalid("secret name"));
        }
        let encoded = secret
            .as_str()
            .ok_or_else(|| GlueError::invalid("secret value"))?;
        let decoded = wire::b64_decode(encoded, "secret value")?;
        if decoded.len() > 4096 {
            return Err(GlueError::new(
                "E_DOCUMENT_TOO_LARGE",
                "secret exceeds 4096 bytes",
            ));
        }
        let mut zeroizing = zeroize::Zeroizing::new(decoded);
        // The decoded buffer is zeroized, but the String built here (and the
        // serde_json/Record copies built from it) are plain allocations. That
        // binding copy is the documented zeroization limit in the crate spec.
        let text = std::str::from_utf8(&zeroizing)
            .map_err(|_| GlueError::invalid("secret value"))?
            .to_string();
        zeroize::Zeroize::zeroize(&mut zeroizing);
        out.push((name.clone(), text));
    }
    Ok(out)
}

fn merge_secret_records(records: &mut Vec<reyin::templates::Record>, secrets: &[(String, String)]) {
    if secrets.is_empty() {
        return;
    }
    if records.is_empty() {
        records.push(reyin::templates::Record::new());
    }
    for record in records.iter_mut() {
        for (name, value) in secrets {
            record.insert(name.clone(), Value::String(value.clone()));
        }
    }
}

fn template_info_json(info: &reyin::templates::TemplateInfo) -> Value {
    json!({
        "id": info.id,
        "name": info.name,
        "description": info.description,
        "size": wire::to_value(&info.size).unwrap_or(Value::Null),
        "kind": wire::to_value(&info.kind).unwrap_or(Value::Null),
    })
}

fn import_table(file_name: &str, sheet: Option<&str>, bytes: Vec<u8>) -> GlueResult<Value> {
    if bytes.len() > 64 * 1024 * 1024 {
        return Err(GlueError::new(
            "E_DOCUMENT_TOO_LARGE",
            "table input exceeds 64 MiB",
        ));
    }
    let lower = file_name.to_ascii_lowercase();
    // XLSX import is disabled unless the non-default `xlsx` feature is on (risk XLSX-02);
    // reject by extension before doing any work on the bytes.
    if cfg!(not(feature = "xlsx")) && (lower.ends_with(".xlsx") || lower.ends_with(".xlsm")) {
        return Err(GlueError::new(
            "E_UNSUPPORTED_FORMAT",
            "XLSX import is temporarily disabled for safety; export the sheet as CSV",
        ));
    }
    let mut opts = reyin_data::ReadOptions::default();
    if lower.ends_with(".csv") || lower.ends_with(".txt") {
        opts.format = Some(reyin_data::Format::Csv);
    } else if lower.ends_with(".tsv") {
        opts.format = Some(reyin_data::Format::Tsv);
    } else if lower.ends_with(".xlsx") {
        // Forwards to the strict reader of `reyin-data`; only compiled with the non-default
        // `xlsx` feature (the early check above rejects it otherwise).
        opts.format = Some(reyin_data::Format::Xlsx);
        opts.sheet = sheet.map(str::to_owned);
    } else {
        return Err(GlueError::new(
            "E_UNSUPPORTED_FORMAT",
            "unsupported table file type",
        ));
    }
    let table = reyin_data::read(reyin_data::Source::bytes(&bytes), &opts)?;
    // The Dart wire format is the legacy one: string headers and string rows.
    let mut rows = Vec::with_capacity(table.rows.len());
    for row in &table.rows {
        if let Some(issue) = row
            .issues
            .iter()
            .find(|i| i.severity == reyin_data::Severity::Error)
        {
            return Err(GlueError::new(
                "E_INVALID_DOCUMENT",
                format!("row {}: {}", row.origin.row_no(), issue.code),
            ));
        }
        rows.push(
            row.cells
                .iter()
                .map(|c| c.text.as_str())
                .collect::<Vec<_>>(),
        );
    }
    Ok(json!({"headers": table.headers, "rows": rows}))
}

fn qr_ecc(value: &str) -> GlueResult<reyin::qr::Ecc> {
    match value {
        "l" => Ok(reyin::qr::Ecc::L),
        "m" => Ok(reyin::qr::Ecc::M),
        "q" => Ok(reyin::qr::Ecc::Q),
        "h" => Ok(reyin::qr::Ecc::H),
        _ => Err(GlueError::invalid("QR ECC level")),
    }
}

fn ecc_name(ecc: reyin::qr::Ecc) -> &'static str {
    match ecc {
        reyin::qr::Ecc::L => "l",
        reyin::qr::Ecc::M => "m",
        reyin::qr::Ecc::Q => "q",
        reyin::qr::Ecc::H => "h",
    }
}

fn fit_request(args: &Map<String, Value>) -> GlueResult<reyin::qr::FitRequest> {
    let encoded = encoded_from_args(args)?;
    let structured: Option<reyin::qr::Payload> = match args.get("structured") {
        Some(value) if !value.is_null() => Some(typed(value, "QR payload")?),
        _ => None,
    };
    let area_width = args
        .get("areaWidth")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .filter(|value| *value > 0)
        .ok_or_else(|| GlueError::invalid("areaWidth"))?;
    let area_height = args
        .get("areaHeight")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .filter(|value| *value > 0)
        .ok_or_else(|| GlueError::invalid("areaHeight"))?;
    let dpi = match args.get("dpi") {
        Some(value) => typed::<reyin::Dpi>(value, "DPI")?,
        None => return Err(GlueError::invalid("dpi")),
    };
    if dpi.x == 0 || dpi.y == 0 || dpi.x > 2_400 || dpi.y > 2_400 {
        return Err(GlueError::invalid("DPI"));
    }
    let min_module_um = args
        .get("minModuleUm")
        .and_then(Value::as_i64)
        .unwrap_or(400) // QR_MIN_MODULE_UM
        .clamp(1, 1_000_000);
    let mut request = reyin::qr::FitRequest::new(
        encoded,
        (reyin::Dots(area_width), reyin::Dots(area_height)),
        dpi,
    );
    request.ecc_min = qr_ecc(opt_text(args, "eccMin")?.unwrap_or("m"))?;
    request.min_module = reyin::Um(min_module_um as i32);
    request.version = args
        .get("version")
        .and_then(Value::as_u64)
        .and_then(|value| u8::try_from(value).ok());
    if let Some(version) = request.version
        && !(1..=40).contains(&version)
    {
        return Err(GlueError::invalid("QR version"));
    }
    if let Some(logo) = args.get("logo").filter(|value| !value.is_null()) {
        let width = logo
            .get("widthUm")
            .and_then(Value::as_i64)
            .ok_or_else(|| GlueError::invalid("logo width"))?;
        let height = logo
            .get("heightUm")
            .and_then(Value::as_i64)
            .ok_or_else(|| GlueError::invalid("logo height"))?;
        if width <= 0 || height <= 0 {
            return Err(GlueError::invalid("logo size"));
        }
        request.logo = Some(reyin::qr::LogoSpec {
            width: reyin::Um(width as i32),
            height: reyin::Um(height as i32),
        });
    }
    request.structured = structured;
    Ok(request)
}

fn encoded_from_args(args: &Map<String, Value>) -> GlueResult<reyin::qr::EncodedPayload> {
    if let Some(value) = args.get("payload").filter(|value| !value.is_null()) {
        let payload: reyin::qr::Payload = typed(value, "QR payload")?;
        return payload.encode().map_err(GlueError::from);
    }
    let data = wire::b64_decode(text(args, "data")?, "QR payload bytes")?;
    let eci_utf8 = args
        .get("eciUtf8")
        .and_then(Value::as_bool)
        .unwrap_or(!data.is_ascii());
    Ok(reyin::qr::EncodedPayload { data, eci_utf8 })
}

fn qr_symbol(
    encoded: reyin::qr::EncodedPayload,
    ecc: reyin::qr::Ecc,
) -> GlueResult<reyin::qr::QrMatrix> {
    let mut request = reyin::qr::FitRequest::new(
        encoded,
        (reyin::Dots(1_000_000), reyin::Dots(1_000_000)),
        reyin::Dpi::square(300),
    );
    request.ecc_min = ecc;
    match reyin::qr::fit(&request) {
        reyin::qr::FitResult::Fits { symbol, .. } => Ok(symbol),
        reyin::qr::FitResult::FitsOnlyAtL { .. } => Err(GlueError::new(
            "E_QR_DOES_NOT_FIT",
            "QR payload fits only at a lower error correction",
        )),
        reyin::qr::FitResult::TooLarge { .. } => Err(GlueError::new(
            "E_QR_DOES_NOT_FIT",
            "QR payload is too large for a symbol",
        )),
    }
}

fn fit_result_json(result: &reyin::qr::FitResult) -> Value {
    match result {
        reyin::qr::FitResult::Fits {
            version,
            ecc,
            module_dots,
            module_um,
            size,
            symbol,
        } => {
            let modules = symbol.size();
            let mut bits = Vec::with_capacity(usize::from(modules) * usize::from(modules));
            for y in 0..u32::from(modules) {
                for x in 0..u32::from(modules) {
                    bits.push(symbol.module(x, y));
                }
            }
            json!({
                "kind": "fits",
                "version": version,
                "ecc": ecc_name(*ecc),
                "moduleDots": module_dots,
                "moduleUm": module_um.0,
                "sizeUm": size.0,
                "symbol": {"version": version, "size": modules, "modules": bits},
            })
        }
        reyin::qr::FitResult::FitsOnlyAtL { suggestions } => json!({
            "kind": "fitsOnlyAtL",
            "suggestions": suggestions_json(suggestions),
        }),
        reyin::qr::FitResult::TooLarge {
            bytes_over,
            suggestions,
        } => json!({
            "kind": "tooLarge",
            "bytesOver": bytes_over,
            "suggestions": suggestions_json(suggestions),
        }),
    }
}

fn suggestions_json(suggestions: &[reyin::qr::Suggestion]) -> Vec<Value> {
    suggestions
        .iter()
        .map(|suggestion| match suggestion {
            reyin::qr::Suggestion::ShorterFormat(name) => {
                json!({"kind": "shorterFormat", "format": name})
            }
            reyin::qr::Suggestion::DropFields(fields) => {
                json!({"kind": "dropFields", "fields": fields})
            }
            reyin::qr::Suggestion::LargerArea { min_side } => {
                json!({"kind": "largerArea", "minSideUm": min_side.0})
            }
            reyin::qr::Suggestion::HigherDpi(dpi) => {
                json!({"kind": "higherDpi", "dpi": dpi})
            }
        })
        .collect()
}

fn synthetic_capabilities(media: &MediaProfile, dpi: reyin::Dpi) -> Capabilities {
    let width = media.size.width.to_dots(dpi.x);
    let head = if width.0 == 0 {
        reyin::Dots(832)
    } else {
        width
    };
    Capabilities {
        resolutions: vec![dpi],
        max_width: head,
        min_length: reyin::Um(1_000),
        max_length: reyin::Um(2_000_000),
        label_modes: vec![LabelMode::TearOff],
        media_tracking: vec![MediaTracking::Gap],
        print_methods: vec![PrintMethod::DirectThermal],
        darkness_pct: IntRange {
            min: 0,
            max: 100,
            default: 50,
        },
        speed_ips_x10: IntRange {
            min: 10,
            max: 100,
            default: 40,
        },
        tear_offset: None,
        media_offset: None,
        rolls: Vec::new(),
        features: Features::empty(),
        bidirectional: true,
    }
}

fn device_target(
    media: &MediaProfile,
    capabilities: Option<&Capabilities>,
) -> GlueResult<reyin::render::DeviceTarget> {
    let fallback_dpi = match &media.dpi {
        DpiChoice::Fixed(dpi) => *dpi,
        DpiChoice::UsePrinter => capabilities
            .and_then(|capabilities| capabilities.resolutions.first().copied())
            .unwrap_or_else(|| reyin::Dpi::square(203)),
    };
    if fallback_dpi.x == 0 || fallback_dpi.y == 0 {
        return Err(GlueError::invalid("media DPI"));
    }
    let owned;
    let capabilities = match capabilities {
        Some(capabilities) => capabilities,
        None => {
            owned = synthetic_capabilities(media, fallback_dpi);
            &owned
        }
    };
    let dpi = match &media.dpi {
        DpiChoice::Fixed(dpi) => *dpi,
        DpiChoice::UsePrinter => capabilities
            .resolutions
            .first()
            .copied()
            .unwrap_or(fallback_dpi),
    };
    if dpi.x == 0 || dpi.y == 0 {
        return Err(GlueError::invalid("media DPI"));
    }
    let mut options = media.options.clone();
    if options.media_size.is_none() {
        options.media_size = Some(media.size);
    }
    if options.media_tracking.is_none() {
        options.media_tracking = Some(match media.kind {
            reyin::MediaKind::DieCut | reyin::MediaKind::Tag => reyin::MediaTracking::Gap,
            reyin::MediaKind::BlackMark => reyin::MediaTracking::Mark,
            reyin::MediaKind::Continuous | reyin::MediaKind::Receipt => {
                reyin::MediaTracking::Continuous
            }
        });
    }
    if options.print_method.is_none() {
        options.print_method = Some(PrintMethod::DirectThermal);
    }
    if options.label_mode.is_none() {
        options.label_mode = Some(LabelMode::TearOff);
    }
    if options.resolution.is_none() {
        options.resolution = Some(dpi);
    }
    if options.roll.is_none() {
        options.roll = Some(reyin::Roll::Main);
    }
    let options = options.resolve(capabilities).map_err(|violations| {
        GlueError::new(
            "E_UNSUPPORTED_OPTION",
            format!(
                "{} option value(s) are invalid for this media",
                violations.len()
            ),
        )
    })?;
    Ok(reyin::render::DeviceTarget {
        dpi,
        head_width: capabilities.max_width,
        feed_rotation: Rotation::R0,
        media: media.clone(),
        language: Language::Zpl,
        options,
    })
}

fn warning_json(warning: &reyin::render::LayoutWarning) -> Value {
    match warning {
        reyin::render::LayoutWarning::OutsideSafeArea { element } => {
            json!({"type": "outside-safe-area", "element": element})
        }
        reyin::render::LayoutWarning::TextCutOff { element } => {
            json!({"type": "text-cut-off", "element": element})
        }
        reyin::render::LayoutWarning::OutsideHead { element } => {
            json!({"type": "outside-head", "element": element})
        }
        reyin::render::LayoutWarning::TextShrunk { element, to_pt } => {
            json!({"type": "text-shrunk", "element": element, "toPt": to_pt})
        }
        reyin::render::LayoutWarning::MissingGlyph { element } => {
            json!({"type": "missing-glyph", "element": element})
        }
        reyin::render::LayoutWarning::BarcodeModuleRounded {
            element,
            from_um,
            to_dots,
        } => json!({
            "type": "barcode-module-rounded",
            "element": element,
            "fromUm": from_um.0,
            "toDots": to_dots,
        }),
        reyin::render::LayoutWarning::QuietZoneOverlap { element, other } => {
            json!({"type": "quiet-zone-overlap", "element": element, "other": other})
        }
        reyin::render::LayoutWarning::QrLowErrorCorrection {
            element,
            used,
            requested,
        } => json!({
            "type": "qr-low-error-correction",
            "element": element,
            "used": ecc_name(*used),
            "requested": ecc_name(*requested),
        }),
        reyin::render::LayoutWarning::QrDense {
            element,
            module_dots,
            module_um,
        } => json!({
            "type": "qr-dense",
            "element": element,
            "moduleDots": module_dots,
            "moduleUm": module_um.0,
        }),
        // LayoutWarning is non_exhaustive; unknown future warnings stay inert.
        _ => json!({"type": "unknown"}),
    }
}

fn preview_json(layout: &reyin::render::Layout, raster: &[u8]) -> Value {
    let mut boxes = Vec::with_capacity(layout.element_boxes.len());
    for (id, rect) in &layout.element_boxes {
        boxes.push(json!({"id": id, "x": rect.x, "y": rect.y, "w": rect.w, "h": rect.h}));
    }
    json!({
        "raster": wire::b64_encode(raster),
        "widthDots": layout.page.width.0,
        "heightDots": layout.page.length.0,
        "dpi": {"x": layout.page.dpi.x, "y": layout.page.dpi.y},
        "warnings": layout.warnings.iter().map(warning_json).collect::<Vec<_>>(),
        "elementBoxes": boxes,
    })
}

async fn layout_preview(state: &Arc<ManagerState>, args: &Map<String, Value>) -> GlueResult<Value> {
    let document: reyin::LabelDocument = typed(required(args, "document")?, "label document")?;
    let media: MediaProfile = typed(required(args, "media")?, "media profile")?;
    let capabilities = match opt_text(args, "printer")? {
        Some(id) => {
            let core = state.core()?;
            let printer = core
                .printer(&printer_id(id)?)
                .await
                .map_err(GlueError::from)?;
            Some(printer.capabilities().await.map_err(GlueError::from)?)
        }
        None => None,
    };
    let target = device_target(&media, capabilities.as_ref())?;
    let renderer = state.renderer();
    tokio::task::spawn_blocking(move || {
        let layout = renderer
            .layout(
                &document,
                &reyin::render::NoAssets,
                &target,
                time::OffsetDateTime::now_utc(),
            )
            .map_err(GlueError::from)?;
        let width = layout.page.width.0;
        let length = layout.page.length.0;
        if width == 0 || length == 0 {
            return Err(GlueError::invalid("preview page geometry"));
        }
        let stride =
            usize::try_from(width.div_ceil(8)).map_err(|_| GlueError::internal("preview width"))?;
        let total = stride
            .checked_mul(
                usize::try_from(length).map_err(|_| GlueError::internal("preview length"))?,
            )
            .ok_or_else(|| GlueError::new("E_DOCUMENT_TOO_LARGE", "preview raster is too large"))?;
        if total > wire::MAX_OUTPUT_BYTES {
            return Err(GlueError::new(
                "E_DOCUMENT_TOO_LARGE",
                "preview raster exceeds 96 MiB",
            ));
        }
        let mut raster = vec![0u8; total];
        renderer
            .rasterize(&layout, length.max(1), &mut |band| {
                band.validate()?;
                if band.width != width {
                    return Err(reyin::Error::new(
                        reyin::ErrorCode::EInternal,
                        "raster band width does not match the page",
                    ));
                }
                let stride = band.stride;
                for row in 0..band.rows {
                    let source = usize::try_from(row)
                        .ok()
                        .and_then(|row| row.checked_mul(stride))
                        .ok_or_else(|| {
                            reyin::Error::new(
                                reyin::ErrorCode::EInternal,
                                "raster band row overflow",
                            )
                        })?;
                    let destination = usize::try_from(band.y.saturating_add(row))
                        .ok()
                        .and_then(|row| row.checked_mul(stride))
                        .ok_or_else(|| {
                            reyin::Error::new(
                                reyin::ErrorCode::EInternal,
                                "raster band offset overflow",
                            )
                        })?;
                    let Some(source_end) = source.checked_add(stride) else {
                        return Err(reyin::Error::new(
                            reyin::ErrorCode::EInternal,
                            "raster band source overflow",
                        ));
                    };
                    let Some(destination_end) = destination.checked_add(stride) else {
                        return Err(reyin::Error::new(
                            reyin::ErrorCode::EInternal,
                            "raster band destination overflow",
                        ));
                    };
                    if source_end > band.data.len() || destination_end > raster.len() {
                        return Err(reyin::Error::new(
                            reyin::ErrorCode::EInternal,
                            "raster band is out of range",
                        ));
                    }
                    raster[destination..destination_end]
                        .copy_from_slice(&band.data[source..source_end]);
                }
                Ok(())
            })
            .map_err(GlueError::from)?;
        Ok(preview_json(&layout, &raster))
    })
    .await
    .map_err(|_| GlueError::internal("preview task failed"))?
}

fn find_qr_payload(elements: &[reyin::Element], element_id: &str) -> Option<Value> {
    for element in elements {
        match element {
            reyin::Element::Qr(qr) if qr.common.id == element_id => {
                return Some(qr.payload.clone());
            }
            reyin::Element::Group(group) => {
                if let Some(payload) = find_qr_payload(&group.children, element_id) {
                    return Some(payload);
                }
            }
            _ => {}
        }
    }
    None
}

async fn qr_verify(state: &Arc<ManagerState>, args: &Map<String, Value>) -> GlueResult<Value> {
    let document: reyin::LabelDocument = typed(required(args, "document")?, "label document")?;
    let element_id = text(args, "elementId")?;
    let media: MediaProfile = typed(required(args, "media")?, "media profile")?;
    let payload_value = find_qr_payload(&document.elements, element_id)
        .ok_or_else(|| GlueError::invalid("QR element"))?;
    let payload: reyin::qr::Payload = typed(&payload_value, "QR payload")?;
    let expected = payload.encode().map_err(GlueError::from)?;
    let target = device_target(&media, None)?;
    let renderer = state.renderer();
    let element_id = element_id.to_string();
    tokio::task::spawn_blocking(move || {
        let layout = renderer
            .layout(
                &document,
                &reyin::render::NoAssets,
                &target,
                time::OffsetDateTime::now_utc(),
            )
            .map_err(GlueError::from)?;
        let width = layout.page.width.0;
        let length = layout.page.length.0;
        let stride =
            usize::try_from(width.div_ceil(8)).map_err(|_| GlueError::internal("page width"))?;
        let total = stride
            .checked_mul(usize::try_from(length).map_err(|_| GlueError::internal("page length"))?)
            .ok_or_else(|| GlueError::new("E_DOCUMENT_TOO_LARGE", "page raster is too large"))?;
        if total > wire::MAX_OUTPUT_BYTES {
            return Err(GlueError::new(
                "E_DOCUMENT_TOO_LARGE",
                "page raster exceeds 96 MiB",
            ));
        }
        let mut raster = vec![0u8; total];
        renderer
            .rasterize(&layout, length.max(1), &mut |band| {
                band.validate()?;
                let row_bytes = band.stride;
                let out_of_range = || {
                    reyin::Error::new(reyin::ErrorCode::EInternal, "raster band is out of range")
                };
                for row in 0..band.rows {
                    // Checked arithmetic, as in the preview sink: a band past the
                    // page is refused, never wrapped or sliced out of bounds.
                    let source = (row as usize)
                        .checked_mul(row_bytes)
                        .ok_or_else(out_of_range)?;
                    let destination = (band.y as usize)
                        .checked_add(row as usize)
                        .and_then(|r| r.checked_mul(row_bytes))
                        .ok_or_else(out_of_range)?;
                    let from = source
                        .checked_add(row_bytes)
                        .and_then(|end| band.data.get(source..end))
                        .ok_or_else(out_of_range)?;
                    let to = destination
                        .checked_add(row_bytes)
                        .and_then(|end| raster.get_mut(destination..end))
                        .ok_or_else(out_of_range)?;
                    to.copy_from_slice(from);
                }
                Ok(())
            })
            .map_err(GlueError::from)?;
        let Some((_, rect)) = layout
            .element_boxes
            .iter()
            .find(|(id, _)| id == &element_id)
        else {
            return Err(GlueError::invalid("QR element box"));
        };
        verify_region(&raster, stride, width, length, *rect, &expected)
    })
    .await
    .map_err(|_| GlueError::internal("QR verification task failed"))?
}

fn verify_region(
    page: &[u8],
    page_stride: usize,
    page_width: u32,
    page_length: u32,
    rect: reyin::DotRect,
    expected: &reyin::qr::EncodedPayload,
) -> GlueResult<Value> {
    if rect.w == 0 || rect.h == 0 {
        return Err(GlueError::invalid("QR element geometry"));
    }
    let right = rect
        .x
        .checked_add(rect.w)
        .ok_or_else(|| GlueError::invalid("QR element geometry"))?;
    let bottom = rect
        .y
        .checked_add(rect.h)
        .ok_or_else(|| GlueError::invalid("QR element geometry"))?;
    if right > page_width || bottom > page_length {
        return Err(GlueError::invalid("QR element geometry"));
    }
    let row_bytes = usize::try_from(rect.w.div_ceil(8))
        .map_err(|_| GlueError::invalid("QR element geometry"))?;
    let rows = usize::try_from(rect.h).map_err(|_| GlueError::invalid("QR element geometry"))?;
    let mut data = vec![0u8; row_bytes * rows];
    for row in 0..rect.h {
        let page_row =
            usize::try_from(rect.y + row).map_err(|_| GlueError::invalid("QR element geometry"))?;
        if (page_row + 1) * page_stride > page.len() {
            return Err(GlueError::invalid("QR element geometry"));
        }
        let source = &page[page_row * page_stride..(page_row + 1) * page_stride];
        for dot in 0..rect.w {
            let x = usize::try_from(rect.x + dot)
                .map_err(|_| GlueError::invalid("QR element geometry"))?;
            let Some(byte) = source.get(x / 8) else {
                return Err(GlueError::invalid("QR element geometry"));
            };
            if byte & (0x80 >> (x % 8)) != 0 {
                let index = (row as usize) * row_bytes + (dot as usize) / 8;
                data[index] |= 0x80 >> (dot % 8);
            }
        }
    }
    let region = reyin::qr::RasterRegion {
        width: reyin::Dots(rect.w),
        height: reyin::Dots(rect.h),
        stride: row_bytes,
        data: &data,
    };
    match reyin::qr::verify(&region, expected) {
        Ok(()) => Ok(json!({"ok": true})),
        Err(failure) => Ok(verify_failure_json(&failure)),
    }
}

fn verify_failure_json(failure: &reyin::qr::VerifyFailure) -> Value {
    let variant = |variant: reyin::qr::RenderVariant| match variant {
        reyin::qr::RenderVariant::Original => "original",
        reyin::qr::RenderVariant::Dilated => "dilated",
        reyin::qr::RenderVariant::Eroded => "eroded",
    };
    match failure {
        reyin::qr::VerifyFailure::Undecodable { variant: which } => json!({
            "ok": false,
            "failure": {"kind": "undecodable", "variant": variant(*which)},
        }),
        reyin::qr::VerifyFailure::ContentMismatch {
            variant: which,
            decoded,
        } => json!({
            "ok": false,
            "failure": {
                "kind": "content-mismatch",
                "variant": variant(*which),
                "decoded": decoded,
            },
        }),
    }
}

fn queue_info_json(info: &reyin::ipp::QueueInfo) -> Value {
    json!({
        "id": info.id,
        "name": info.name,
        "slug": info.slug,
        "uris": info.uris,
    })
}

async fn ipp_start(state: &Arc<ManagerState>, args: &Map<String, Value>) -> GlueResult<Value> {
    let mut config = reyin::ipp::IppConfig::default();
    if let Some(value) = args.get("bind").filter(|value| !value.is_null()) {
        let Some(items) = value.as_array() else {
            return Err(GlueError::invalid("IPP bind addresses"));
        };
        if items.is_empty() || items.len() > 4 {
            return Err(GlueError::invalid("IPP bind addresses"));
        }
        let mut addrs = Vec::with_capacity(items.len());
        for item in items {
            let text = item
                .as_str()
                .ok_or_else(|| GlueError::invalid("IPP bind address"))?;
            let addr: std::net::SocketAddr = text
                .parse()
                .map_err(|_| GlueError::invalid("IPP bind address"))?;
            // The binding has no TLS member in v1, so only loopback is allowed (CH-2,
            // BND-3); the core refuses a non-loopback bind for local-only administration too.
            reyin_channel::EndpointPolicy::check_bind(addr, false)?;
            addrs.push(addr);
        }
        config.bind = addrs;
    }
    if let Some(hostname) = opt_text(args, "hostname")? {
        if hostname.is_empty() || hostname.len() > 255 {
            return Err(GlueError::invalid("IPP hostname"));
        }
        config.hostname = hostname.to_string();
    }
    if let Some(template) = opt_text(args, "nameTemplate")? {
        if template.len() > 255 {
            return Err(GlueError::invalid("IPP name template"));
        }
        config.name_template = template.to_string();
    }
    if let Some(max) = args.get("maxDocumentBytes").and_then(Value::as_u64) {
        config.max_document_bytes = max.clamp(1, 64 * 1024 * 1024);
    }
    if let Some(web_ui) = args.get("webUi").and_then(Value::as_bool) {
        config.web_ui = web_ui;
    }
    let wants_host_registrar = state.host_mode
        || args
            .get("dnsSdHost")
            .and_then(Value::as_bool)
            .unwrap_or(false);
    if wants_host_registrar {
        config.dns_sd = reyin::ipp::DnsSdMode::Host(Arc::new(crate::host::DartNsdRegistrar::new(
            Arc::clone(&state.bridge),
        )));
    }
    config.admin_auth = reyin::ipp::AdminAuth::LocalOnly;
    let core = state.core()?;
    if core.printers().await.is_empty() {
        // The IPP queues describe known printers; run one bounded discovery when the
        // journal is still empty (the editor starts the server right after init).
        let _ = core.discover(Duration::from_secs(2)).await;
    }
    let server = reyin::ipp::serve(core, config)
        .await
        .map_err(GlueError::from)?;
    let queues: Vec<Value> = server.queues().iter().map(queue_info_json).collect();
    let addrs: Vec<String> = server.addrs().iter().map(ToString::to_string).collect();
    *state.ipp.lock().unwrap_or_else(PoisonError::into_inner) = Some(IppHandle { server });
    Ok(json!({"queues": queues, "addrs": addrs}))
}

#[cfg(all(test, not(feature = "xlsx")))]
mod xlsx_disabled_tests {
    use super::import_table;

    #[test]
    fn xlsx_files_are_rejected_with_unsupported_format() {
        for name in ["a.xlsx", "B.XLSM"] {
            let Err(err) = import_table(name, None, b"PK\x03\x04".to_vec()) else {
                panic!("xlsx must be rejected");
            };
            assert_eq!(err.code, "E_UNSUPPORTED_FORMAT");
        }
    }

    #[test]
    fn import_error_maps_to_unsupported_format() {
        let err: crate::error::GlueError = reyin_data::DataError::Unsupported {
            what: "xlsx".to_owned(),
        }
        .into();
        assert_eq!(err.code, "E_UNSUPPORTED_FORMAT");
    }
}
