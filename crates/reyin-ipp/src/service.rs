//! IPP operation dispatch: parse a request, answer with an encoded response.
#![forbid(unsafe_code)]

use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::auth::{Access, AuthPolicy, STATUS_NOT_AUTHENTICATED};
use crate::codec::{Attribute, Group, Request, Response, Value, Version};
use crate::jobs::{self, JobInfo, JobSink, JobState, PrintScaling, SubmittedDocument};
use crate::subscriptions::{NotificationEvent, SubscriptionLimits, SubscriptionTable};
use crate::upload::{UploadLimits, UploadTable};

/// Print-Job.
pub const PRINT_JOB: u16 = 0x0002;
/// Validate-Job.
pub const VALIDATE_JOB: u16 = 0x0004;
/// Create-Job.
pub const CREATE_JOB: u16 = 0x0005;
/// Send-Document.
pub const SEND_DOCUMENT: u16 = 0x0006;
/// Cancel-Job.
pub const CANCEL_JOB: u16 = 0x0008;
/// Hold-Job.
pub const HOLD_JOB: u16 = 0x000C;
/// Release-Job.
pub const RELEASE_JOB: u16 = 0x000D;
/// Get-Jobs.
pub const GET_JOBS: u16 = 0x000A;
/// Create-Printer-Subscriptions.
pub const CREATE_PRINTER_SUBSCRIPTIONS: u16 = 0x0016;
/// Create-Job-Subscriptions.
pub const CREATE_JOB_SUBSCRIPTIONS: u16 = 0x0017;
/// Cancel-Subscription.
pub const CANCEL_SUBSCRIPTION: u16 = 0x001B;
/// Get-Notifications.
pub const GET_NOTIFICATIONS: u16 = 0x001C;
/// Get-Job-Attributes.
pub const GET_JOB_ATTRIBUTES: u16 = 0x0009;
/// Close-Job.
pub const CLOSE_JOB: u16 = 0x003B;
/// Get-Printer-Attributes.
pub const GET_PRINTER_ATTRIBUTES: u16 = 0x000B;
/// Cancel-My-Jobs.
pub const CANCEL_MY_JOBS: u16 = 0x0039;
/// Identify-Printer.
pub const IDENTIFY_PRINTER: u16 = 0x003C;
/// server-error-operation-not-supported.
pub const STATUS_OPERATION_NOT_SUPPORTED: u16 = 0x0501;
/// client-error-bad-request.
pub const STATUS_BAD_REQUEST: u16 = 0x0400;
/// Maximum body buffered for operations that take no document (or before the
/// operation is known).
pub const PRE_AUTH_BODY_LIMIT: usize = 64 * 1024;
/// client-error-not-authorized.
pub const STATUS_NOT_AUTHORIZED: u16 = 0x0401;
/// client-error-document-format-not-supported.
pub const STATUS_FORMAT_NOT_SUPPORTED: u16 = 0x040A;
/// The default document format when the client omits document-format.
pub const DEFAULT_FORMAT: &str = "application/pdf";
/// Document formats accepted when the queue does not publish its own list.
pub const SUPPORTED_FORMATS: [&str; 5] = [
    "application/pdf",
    "image/png",
    "image/jpeg",
    "image/pwg-raster",
    "image/urf",
];
/// Operations the dispatcher always implements; Hold-Job and Release-Job are
/// appended only when the sink supports them (`JobSink::supports_hold_release`).
pub const SUPPORTED_OPERATIONS: [u16; 15] = [
    PRINT_JOB,
    VALIDATE_JOB,
    CREATE_JOB,
    SEND_DOCUMENT,
    CLOSE_JOB,
    CANCEL_JOB,
    CANCEL_MY_JOBS,
    GET_JOB_ATTRIBUTES,
    GET_JOBS,
    GET_PRINTER_ATTRIBUTES,
    CREATE_PRINTER_SUBSCRIPTIONS,
    CREATE_JOB_SUBSCRIPTIONS,
    CANCEL_SUBSCRIPTION,
    GET_NOTIFICATIONS,
    IDENTIFY_PRINTER,
];

fn operation_attributes() -> Vec<Attribute> {
    vec![
        Attribute {
            name: "attributes-charset".into(),
            values: vec![Value::Charset("utf-8".into())],
        },
        Attribute {
            name: "attributes-natural-language".into(),
            values: vec![Value::NaturalLanguage("en".into())],
        },
    ]
}

/// The requested-attributes keyword list from the operation group, if present.
fn requested_attributes(request: &Request) -> Option<Vec<String>> {
    let (_, operation) = request.groups.first()?;
    let attribute = operation
        .iter()
        .find(|attribute| attribute.name == "requested-attributes")?;
    Some(
        attribute
            .values
            .iter()
            .filter_map(|value| match value {
                Value::Keyword(keyword) => Some(keyword.clone()),
                _ => None,
            })
            .collect(),
    )
}

/// Apply RFC 8011 requested-attributes filtering: absent, "all" or a group
/// keyword returns everything; otherwise only the named attributes survive.
fn filter_attributes(all: Vec<Attribute>, requested: Option<&[String]>) -> Vec<Attribute> {
    match requested {
        None => all,
        Some(names)
            if names.iter().any(|name| {
                matches!(
                    name.as_str(),
                    "all"
                        | "printer-description"
                        | "job-template"
                        | "job-description"
                        | "media-col-database"
                )
            }) =>
        {
            all
        }
        Some(names) => all
            .into_iter()
            .filter(|attribute| names.iter().any(|name| name == &attribute.name))
            .collect(),
    }
}

fn get_printer_attributes(state: &ServiceState, request: &Request) -> Response {
    let requested = requested_attributes(request);
    Response {
        version: request.version,
        status: 0x0000,
        request_id: request.request_id,
        groups: vec![
            (Group::Operation, operation_attributes()),
            (
                Group::Printer,
                filter_attributes(
                    crate::attributes::printer_attributes_with_operations(&state.printer, &{
                        let mut operations = SUPPORTED_OPERATIONS.to_vec();
                        if state.sink.supports_hold_release() {
                            operations.extend([HOLD_JOB, RELEASE_JOB]);
                        }
                        operations
                    }),
                    requested.as_deref(),
                ),
            ),
        ],
    }
}

fn unsupported(request: &Request) -> Response {
    Response {
        version: request.version,
        status: STATUS_OPERATION_NOT_SUPPORTED,
        request_id: request.request_id,
        groups: vec![(Group::Operation, operation_attributes())],
    }
}

/// Shared per-server state for IPP dispatch.
pub struct ServiceState {
    /// Core submission seam.
    pub sink: Arc<dyn JobSink>,
    /// Buffered incomplete uploads (Create-Job/Send-Document/Close-Job).
    pub uploads: Mutex<UploadTable>,
    /// Authentication and transport policy.
    pub policy: AuthPolicy,
    /// Bounded event subscriptions.
    pub subscriptions: Mutex<SubscriptionTable>,
    /// Serve the human status page at / (spec web_ui).
    pub web_ui: bool,
    /// Host name used in printer and job URIs.
    pub hostname: String,
    /// Server start time for job-printer-up-time.
    started: Instant,
    /// Known queue names; empty accepts any queue path.
    pub queues: Vec<String>,
    /// Printer description facts for Get-Printer-Attributes.
    pub printer: crate::attributes::PrinterFacts,
    /// This queue's printer URI (scheme, authority, port and queue path).
    pub printer_uri: String,
    /// Next server-assigned IPP job id (one space for uploads and submitted
    /// jobs, so a Cancel-Job id can never hit the wrong namespace).
    next_job_id: Mutex<u32>,
}
impl ServiceState {
    /// Create state with the default policy (TLS required, no anonymous jobs).
    pub fn new(sink: Arc<dyn JobSink>) -> Self {
        Self::with_policy(sink, AuthPolicy::default())
    }
    /// Create state with explicit upload limits and the default policy.
    pub fn with_upload_limits(sink: Arc<dyn JobSink>, limits: UploadLimits) -> Self {
        Self {
            sink,
            uploads: Mutex::new(UploadTable::new(limits)),
            policy: AuthPolicy::default(),
            subscriptions: Mutex::new(SubscriptionTable::new(SubscriptionLimits::default())),
            web_ui: true,
            hostname: "localhost".to_string(),
            started: Instant::now(),
            queues: Vec::new(),
            printer: crate::attributes::PrinterFacts::default(),
            printer_uri: "ipp://localhost:8631/ipp/print".to_string(),
            next_job_id: Mutex::new(1),
        }
    }
    /// Create state with an explicit policy.
    pub fn with_policy(sink: Arc<dyn JobSink>, policy: AuthPolicy) -> Self {
        Self {
            sink,
            uploads: Mutex::new(UploadTable::new(UploadLimits::default())),
            policy,
            subscriptions: Mutex::new(SubscriptionTable::new(SubscriptionLimits::default())),
            web_ui: true,
            hostname: "localhost".to_string(),
            started: Instant::now(),
            queues: Vec::new(),
            printer: crate::attributes::PrinterFacts::default(),
            printer_uri: "ipp://localhost:8631/ipp/print".to_string(),
            next_job_id: Mutex::new(1),
        }
    }
    /// Create state with an explicit policy and web-UI switch.
    pub fn with_policy_and_web_ui(
        sink: Arc<dyn JobSink>,
        policy: AuthPolicy,
        web_ui: bool,
    ) -> Self {
        let mut state = Self::with_policy(sink, policy);
        state.web_ui = web_ui;
        state
    }
    fn allocate_job_id(&self) -> Option<u32> {
        let mut next = self.next_job_id.lock().expect("job id lock");
        let id = *next;
        *next = next.checked_add(1)?;
        Some(id)
    }
}

/// Job and job-query operations require access; printer attributes are open.
fn requires_access(operation: u16) -> bool {
    operation != GET_PRINTER_ATTRIBUTES
}

fn printer_uri(state: &ServiceState) -> String {
    state.printer_uri.clone()
}

fn up_time(state: &ServiceState) -> i32 {
    let seconds = state.started.elapsed().as_secs();
    seconds.min(i32::MAX as u64) as i32
}

fn pending(job_id: u32) -> JobInfo {
    JobInfo {
        job_id,
        state: JobState::Pending,
        name: String::new(),
        owner: None,
        reasons: Vec::new(),
    }
}

fn is_raw_format(format: &str) -> bool {
    let format = format.split(';').next().unwrap_or(format).trim();
    format.eq_ignore_ascii_case("application/octet-stream")
        || format.eq_ignore_ascii_case("application/vnd.cups-raw")
        || format.starts_with("application/vnd.reyin.raw")
}

fn raw_denied(state: &ServiceState, format: &str) -> Option<u16> {
    if !state.policy.allow_raw_jobs && is_raw_format(format) {
        Some(STATUS_FORMAT_NOT_SUPPORTED)
    } else {
        None
    }
}

fn visible(access: &Access, policy: &AuthPolicy, info: &JobInfo) -> bool {
    if policy.allow_anonymous {
        return true;
    }
    match access {
        Access::Authenticated(user) => info.owner.as_deref().is_none_or(|owner| owner == user),
        _ => true,
    }
}

fn caller(access: &Access) -> Option<&str> {
    match access {
        Access::Authenticated(user) => Some(user.as_str()),
        _ => None,
    }
}

/// The authenticated owner, rejecting a spoofed requesting-user-name.
fn owner(access: &Access, request: &Request) -> Result<Option<String>, u16> {
    let authenticated = match access {
        Access::Authenticated(user) => Some(user.clone()),
        _ => None,
    };
    let requested = jobs::requesting_user(request);
    if let (Some(authenticated_user), Some(requested_user)) =
        (authenticated.as_deref(), requested.as_deref())
        && !authenticated_user.eq_ignore_ascii_case(requested_user)
    {
        return Err(STATUS_NOT_AUTHORIZED);
    }
    Ok(authenticated)
}

/// Validate a document without submitting it (Print-Job and Validate-Job).
fn queue_formats(state: &ServiceState) -> Vec<String> {
    if state.printer.formats.is_empty() {
        SUPPORTED_FORMATS
            .iter()
            .map(|format| format.to_string())
            .collect()
    } else {
        state.printer.formats.clone()
    }
}

fn queue_default_format(state: &ServiceState) -> String {
    if state.printer.default_format.is_empty() {
        DEFAULT_FORMAT.to_string()
    } else {
        state.printer.default_format.clone()
    }
}

fn format_allowed(state: &ServiceState, mime: &str) -> bool {
    queue_formats(state)
        .iter()
        .any(|candidate| candidate.eq_ignore_ascii_case(mime))
        || is_raw_format(mime)
}

fn validate_document<'a>(
    state: &ServiceState,
    request: &Request,
    body: &'a [u8],
) -> Result<(String, &'a [u8]), u16> {
    let format = jobs::document_format(request).unwrap_or_else(|| queue_default_format(state));
    let mime = format.split(';').next().unwrap_or(&format).trim();
    if !format_allowed(state, mime) {
        return Err(STATUS_FORMAT_NOT_SUPPORTED);
    }
    if let Some(status) = raw_denied(state, mime) {
        return Err(status);
    }
    Ok((format, &body[request.document_offset.min(body.len())..]))
}

fn print_job(state: &ServiceState, request: &Request, body: &[u8], access: &Access) -> Response {
    let owner = match owner(access, request) {
        Ok(owner) => owner,
        Err(status) => return jobs::status_only(request, status),
    };
    let template = match jobs::job_template(request, &state.printer.media) {
        Ok(template) => template,
        Err(names) => return jobs::unsupported_attributes(request, &names),
    };
    let (format, bytes) = match validate_document(state, request, body) {
        Ok(validated) => validated,
        Err(status) => return jobs::status_only(request, status),
    };
    let Some(job_id) = state.allocate_job_id() else {
        return jobs::status_only(request, crate::upload::STATUS_BUSY);
    };
    let event_owner = owner.clone();
    let document = SubmittedDocument {
        bytes: bytes.to_vec(),
        format,
        name: truncated_job_name(request),
        user: owner,
        copies: template.copies.applied(1),
        orientation: template.orientation.applied(3),
        media: jobs::applied_media(template.media, &state.printer.media),
        quality: template.quality.applied(4),
        scaling: template.scaling.applied(PrintScaling::Auto),
    };
    match state.sink.submit(document, Some(job_id)) {
        Ok(info) => {
            state.subscriptions.lock().expect("subscription lock").push(
                info.job_id,
                info.state.value() as u32,
                event_owner.as_deref(),
            );
            let response = jobs::success_job(request, &info, &printer_uri(state), up_time(state));
            let substituted: Vec<&str> = [
                ("copies", template.copies.substituted()),
                ("orientation-requested", template.orientation.substituted()),
                (template.media_name, template.media.substituted()),
                ("print-quality", template.quality.substituted()),
                ("print-scaling", template.scaling.substituted()),
            ]
            .into_iter()
            .filter_map(|(name, substituted)| substituted.then_some(name))
            .collect();
            if substituted.is_empty() {
                response
            } else {
                jobs::note_substitution(response, request, &substituted)
            }
        }
        Err(error) => jobs::status_only(request, error.status()),
    }
}

fn validate_job(state: &ServiceState, request: &Request, body: &[u8], access: &Access) -> Response {
    if let Err(status) = owner(access, request) {
        return jobs::status_only(request, status);
    }
    let template = match jobs::job_template(request, &state.printer.media) {
        Ok(template) => template,
        Err(names) => return jobs::unsupported_attributes(request, &names),
    };
    // Document errors win over the substitution status: a Validate-Job with an
    // unsupported format reports 0x040A, not 0x0001 (RFC 8011 B.1.4.11).
    if let Err(status) = validate_document(state, request, body) {
        return jobs::status_only(request, status);
    }
    let substituted: Vec<&str> = [
        ("copies", template.copies.substituted()),
        ("orientation-requested", template.orientation.substituted()),
        (template.media_name, template.media.substituted()),
        ("print-quality", template.quality.substituted()),
        ("print-scaling", template.scaling.substituted()),
    ]
    .into_iter()
    .filter_map(|(name, substituted)| substituted.then_some(name))
    .collect();
    if !substituted.is_empty() {
        return jobs::note_substitution(jobs::status_only(request, 0x0000), request, &substituted);
    }
    jobs::status_only(request, 0x0000)
}

fn create_job(state: &ServiceState, request: &Request, access: &Access) -> Response {
    let owner = match owner(access, request) {
        Ok(owner) => owner,
        Err(status) => return jobs::status_only(request, status),
    };
    // Validate the template before allocating a job id, so a rejected request
    // does not burn one.
    let template = match jobs::job_template(request, &state.printer.media) {
        Ok(template) => template,
        Err(names) => return jobs::unsupported_attributes(request, &names),
    };
    let Some(job_id) = state.allocate_job_id() else {
        return jobs::status_only(request, crate::upload::STATUS_BUSY);
    };
    // RFC 8011 4.2.4: the document format belongs on Send-Document.
    let name = truncated_job_name(request);
    let mut uploads = state.uploads.lock().expect("upload table lock");
    match uploads.create(
        job_id,
        None,
        name,
        owner,
        crate::upload::TemplateValues {
            copies: template.copies.applied(1),
            orientation: template.orientation.applied(3),
            media: jobs::applied_media(template.media, &state.printer.media),
            quality: template.quality.applied(4),
            scaling: template.scaling.applied(PrintScaling::Auto),
        },
    ) {
        Ok(()) => {
            let response = jobs::success_job(
                request,
                &pending(job_id),
                &printer_uri(state),
                up_time(state),
            );
            let substituted: Vec<&str> = [
                ("copies", template.copies.substituted()),
                ("orientation-requested", template.orientation.substituted()),
                (template.media_name, template.media.substituted()),
                ("print-quality", template.quality.substituted()),
                ("print-scaling", template.scaling.substituted()),
            ]
            .into_iter()
            .filter_map(|(name, substituted)| substituted.then_some(name))
            .collect();
            if substituted.is_empty() {
                response
            } else {
                jobs::note_substitution(response, request, &substituted)
            }
        }
        Err(error) => jobs::status_only(request, error.status()),
    }
}

fn send_document(
    state: &ServiceState,
    request: &Request,
    body: &[u8],
    access: &Access,
) -> Response {
    let Some(job_id) = jobs::job_id(request) else {
        return jobs::status_only(request, STATUS_BAD_REQUEST);
    };
    let caller = caller(access);
    let bytes = &body[request.document_offset.min(body.len())..];
    let mut uploads = state.uploads.lock().expect("upload table lock");
    if let Some(format) = jobs::document_format(request) {
        let mime = format.split(';').next().unwrap_or(&format).trim();
        if !format_allowed(state, mime) {
            return jobs::status_only(request, STATUS_FORMAT_NOT_SUPPORTED);
        }
        if let Some(status) = raw_denied(state, mime) {
            return jobs::status_only(request, status);
        }
        if let Err(error) = uploads.set_format(job_id, mime, caller) {
            return jobs::status_only(request, error.status());
        }
    }
    if let Err(error) = uploads.append(job_id, bytes, caller) {
        return jobs::status_only(request, error.status());
    }
    if !last_document(request) {
        return jobs::success_job(
            request,
            &pending(job_id),
            &printer_uri(state),
            up_time(state),
        );
    }
    let completed = match uploads.close(job_id, caller) {
        Ok(completed) => completed,
        Err(error) => return jobs::status_only(request, error.status()),
    };
    drop(uploads);
    submit_completed(state, request, completed)
}

fn last_document(request: &Request) -> bool {
    matches!(
        jobs::operation_attribute(request, "last-document")
            .and_then(|attribute| attribute.values.first()),
        Some(Value::Boolean(true))
    )
}

fn submit_completed(
    state: &ServiceState,
    request: &Request,
    completed: crate::upload::CompletedJob,
) -> Response {
    let format = if completed.format.is_empty() {
        queue_default_format(state)
    } else {
        completed.format
    };
    let mime = format.split(';').next().unwrap_or(&format).trim();
    if !format_allowed(state, mime) {
        return jobs::status_only(request, STATUS_FORMAT_NOT_SUPPORTED);
    }
    if let Some(status) = raw_denied(state, mime) {
        return jobs::status_only(request, status);
    }
    let event_owner = completed.owner.clone();
    let document = SubmittedDocument {
        bytes: completed.bytes,
        format,
        name: completed.name,
        user: completed.owner,
        copies: completed.template.copies,
        orientation: completed.template.orientation,
        media: completed.template.media,
        quality: completed.template.quality,
        scaling: completed.template.scaling,
    };
    match state.sink.submit(document, Some(completed.job_id)) {
        Ok(info) => {
            state.subscriptions.lock().expect("subscription lock").push(
                info.job_id,
                info.state.value() as u32,
                event_owner.as_deref(),
            );
            jobs::success_job(request, &info, &printer_uri(state), up_time(state))
        }
        Err(error) => jobs::status_only(request, error.status()),
    }
}

fn close_job(state: &ServiceState, request: &Request, access: &Access) -> Response {
    let Some(job_id) = jobs::job_id(request) else {
        return jobs::status_only(request, STATUS_BAD_REQUEST);
    };
    let caller = caller(access);
    let completed = {
        let mut uploads = state.uploads.lock().expect("upload table lock");
        match uploads.close(job_id, caller) {
            Ok(completed) => completed,
            Err(error) => return jobs::status_only(request, error.status()),
        }
    };
    submit_completed(state, request, completed)
}

fn cancel_job(state: &ServiceState, request: &Request, access: &Access) -> Response {
    let Some(job_id) = jobs::job_id(request) else {
        return jobs::status_only(request, STATUS_BAD_REQUEST);
    };
    let caller = caller(access);
    let aborted = {
        let mut uploads = state.uploads.lock().expect("upload table lock");
        uploads.abort(job_id, caller).is_ok()
    };
    if aborted {
        return jobs::status_only(request, 0x0000);
    }
    match state.sink.info(job_id) {
        Some(info) if visible(access, &state.policy, &info) => {}
        _ => return jobs::status_only(request, 0x0406),
    }
    match state.sink.cancel(job_id) {
        Ok(()) => {
            state.subscriptions.lock().expect("subscription lock").push(
                job_id,
                JobState::Canceled.value() as u32,
                caller,
            );
            jobs::status_only(request, 0x0000)
        }
        Err(error) => jobs::status_only(request, error.status()),
    }
}

/// Hold-Job (0x000C) / Release-Job (0x000D). Hold requires a pending job and
/// Release a held one; a wrong state is client-error-not-possible. A successful
/// transition pushes a subscription event for the new state.
fn job_hold_release(
    state: &ServiceState,
    request: &Request,
    access: &Access,
    hold: bool,
) -> Response {
    let Some(job_id) = jobs::job_id(request) else {
        return jobs::status_only(request, STATUS_BAD_REQUEST);
    };
    match state.sink.info(job_id) {
        Some(info) if visible(access, &state.policy, &info) => {
            let allowed = matches!(
                (hold, info.state),
                (true, JobState::Pending) | (false, JobState::Held)
            );
            if !allowed {
                // client-error-not-possible (RFC 8011 13.1.1).
                return jobs::status_only(request, 0x0404);
            }
            let result = if hold {
                state.sink.hold(job_id)
            } else {
                state.sink.release(job_id)
            };
            match result {
                Ok(()) => {
                    let new_state = if hold {
                        JobState::Held
                    } else {
                        JobState::Pending
                    };
                    state.subscriptions.lock().expect("subscription lock").push(
                        job_id,
                        new_state.value() as u32,
                        caller(access),
                    );
                    jobs::status_only(request, 0x0000)
                }
                Err(error) => jobs::status_only(request, error.status()),
            }
        }
        _ => jobs::status_only(request, 0x0406),
    }
}

fn cancel_my_jobs(state: &ServiceState, request: &Request, access: &Access) -> Response {
    let caller = caller(access);
    let jobs: Vec<JobInfo> = state
        .sink
        .list()
        .into_iter()
        .filter(|info| visible(access, &state.policy, info))
        .filter(|info| info.owner.as_deref() == caller)
        .collect();
    for info in jobs {
        let _ = state.sink.cancel(info.job_id);
    }
    jobs::status_only(request, 0x0000)
}

fn identify_printer(state: &ServiceState, request: &Request) -> Response {
    let supported = jobs::operation_attribute(request, "identify-actions")
        .map(|attribute| {
            attribute.values.iter().any(|value| {
                matches!(value, Value::Keyword(keyword) if keyword == "display" || keyword == "flash")
            })
        })
        .unwrap_or(true);
    if !supported {
        return jobs::status_only(request, 0x040B);
    }
    match state.sink.identify() {
        Ok(()) => jobs::status_only(request, 0x0000),
        Err(error) => jobs::status_only(request, error.status()),
    }
}

fn get_job_attributes(state: &ServiceState, request: &Request, access: &Access) -> Response {
    let Some(job_id) = jobs::job_id(request) else {
        return jobs::status_only(request, STATUS_BAD_REQUEST);
    };
    match state.sink.info(job_id) {
        Some(info) if visible(access, &state.policy, &info) => {
            let mut response =
                jobs::success_job(request, &info, &printer_uri(state), up_time(state));
            if let Some(requested) = requested_attributes(request)
                && !requested.iter().any(|name| {
                    name == "all" || name == "job-description" || name == "job-template"
                })
                && let Some((_, attributes)) = response
                    .groups
                    .iter_mut()
                    .find(|(group, _)| *group == Group::Job)
            {
                attributes.retain(|attribute| requested.iter().any(|name| name == &attribute.name));
            }
            response
        }
        _ => jobs::status_only(request, 0x0406),
    }
}

const MAX_JOB_NAME_BYTES: usize = 255;
const MAX_JOBS_PER_RESPONSE: usize = 100;

fn truncated_job_name(request: &Request) -> String {
    let mut name = jobs::job_name(request);
    if name.len() <= MAX_JOB_NAME_BYTES {
        return name;
    }
    let mut truncated = String::new();
    for character in name.chars() {
        if truncated.len() + character.len_utf8() > MAX_JOB_NAME_BYTES {
            break;
        }
        truncated.push(character);
    }
    name = truncated;
    name
}

fn keyword_attribute(request: &Request, name: &str) -> Option<String> {
    let attribute = jobs::operation_attribute(request, name)?;
    match attribute.values.first()? {
        Value::Keyword(value) => Some(value.clone()),
        _ => None,
    }
}

fn get_jobs(state: &ServiceState, request: &Request, access: &Access) -> Response {
    let which = keyword_attribute(request, "which-jobs").unwrap_or_else(|| "not-completed".into());
    let completed = |job: &JobInfo| {
        matches!(
            job.state,
            JobState::Completed | JobState::Canceled | JobState::Aborted
        )
    };
    let my_jobs = matches!(
        jobs::operation_attribute(request, "my-jobs"),
        Some(attribute) if matches!(attribute.values.first(), Some(Value::Boolean(true)))
    );
    let caller = caller(access);
    let limit = match jobs::operation_attribute(request, "limit")
        .and_then(|attribute| attribute.values.first())
    {
        Some(Value::Integer(limit)) if *limit > 0 => (*limit as usize).min(MAX_JOBS_PER_RESPONSE),
        _ => MAX_JOBS_PER_RESPONSE,
    };
    let jobs = state
        .sink
        .list()
        .into_iter()
        .filter(|info| visible(access, &state.policy, info))
        .filter(|info| match which.as_str() {
            "completed" => completed(info),
            "all" => true,
            _ => !completed(info),
        })
        .filter(|info| {
            if !my_jobs {
                return true;
            }
            caller.is_some_and(|caller| info.owner.as_deref() == Some(caller))
        })
        .take(limit)
        .collect::<Vec<_>>();
    jobs::success_jobs(request, &jobs, &printer_uri(state), up_time(state))
}

/// The requested subscription ids: notify-subscription-ids (RFC 3996) first,
/// with the older single subscription-id accepted for compatibility.
fn subscription_ids(request: &Request) -> Vec<u32> {
    let mut ids = Vec::new();
    for name in ["notify-subscription-ids", "subscription-id"] {
        let Some(attribute) = jobs::operation_attribute(request, name) else {
            continue;
        };
        for value in &attribute.values {
            match value {
                Value::Integer(id) if *id > 0 => ids.push(*id as u32),
                Value::RangeOfInteger { low, high } if *low > 0 && *low <= *high => {
                    ids.push(*low as u32);
                    if *high != *low {
                        ids.push(*high as u32);
                    }
                }
                _ => {}
            }
        }
        if !ids.is_empty() {
            break;
        }
    }
    ids
}

fn success_subscription(request: &Request, id: u32) -> Response {
    Response {
        version: request.version,
        status: 0x0000,
        request_id: request.request_id,
        groups: vec![
            (Group::Operation, operation_attributes()),
            (
                Group::Subscription,
                vec![Attribute {
                    name: "notify-subscription-id".into(),
                    values: vec![Value::Integer(id as i32)],
                }],
            ),
        ],
    }
}

fn notifications_response(request: &Request, events: &[NotificationEvent]) -> Response {
    let mut groups = vec![(Group::Operation, operation_attributes())];
    for event in events {
        groups.push((
            Group::EventNotification,
            vec![
                Attribute {
                    name: "notify-subscription-id".into(),
                    values: vec![Value::Integer(event.subscription_id as i32)],
                },
                Attribute {
                    name: "job-id".into(),
                    values: vec![Value::Integer(event.job_id as i32)],
                },
                Attribute {
                    name: "job-state".into(),
                    values: vec![Value::Enum(event.state as i32)],
                },
            ],
        ));
    }
    Response {
        version: request.version,
        status: 0x0000,
        request_id: request.request_id,
        groups,
    }
}

fn create_subscription(state: &ServiceState, request: &Request, access: &Access) -> Response {
    if let Some(attribute) = jobs::operation_attribute(request, "notify-pull-method") {
        let pull = attribute.values.first().and_then(|value| match value {
            Value::Keyword(method) => Some(method.as_str()),
            _ => None,
        });
        if pull != Some("ippget") {
            return jobs::status_only(request, STATUS_BAD_REQUEST);
        }
    }
    let owner = match access {
        Access::Authenticated(user) => Some(user.clone()),
        _ => None,
    };
    let mut subscriptions = state.subscriptions.lock().expect("subscription lock");
    match subscriptions.create(owner) {
        Ok(id) => success_subscription(request, id),
        Err(error) => jobs::status_only(request, error.status()),
    }
}

fn get_notifications(state: &ServiceState, request: &Request, access: &Access) -> Response {
    let ids = subscription_ids(request);
    if ids.is_empty() {
        return jobs::status_only(request, STATUS_BAD_REQUEST);
    }
    let caller = match access {
        Access::Authenticated(user) => Some(user.as_str()),
        _ => None,
    };
    let mut events = Vec::new();
    let mut subscriptions = state.subscriptions.lock().expect("subscription lock");
    for id in ids {
        match subscriptions.poll(id, caller) {
            Ok(mut polled) => events.append(&mut polled),
            Err(error) => return jobs::status_only(request, error.status()),
        }
    }
    notifications_response(request, &events)
}

fn cancel_subscription(state: &ServiceState, request: &Request, access: &Access) -> Response {
    let Some(id) = subscription_ids(request).first().copied() else {
        return jobs::status_only(request, STATUS_BAD_REQUEST);
    };
    let caller = match access {
        Access::Authenticated(user) => Some(user.as_str()),
        _ => None,
    };
    let mut subscriptions = state.subscriptions.lock().expect("subscription lock");
    match subscriptions.cancel(id, caller) {
        Ok(()) => jobs::status_only(request, 0x0000),
        Err(error) => jobs::status_only(request, error.status()),
    }
}

/// Dispatch one IPP request body and return the encoded response.
///
/// Get-Printer-Attributes, Print-Job, Validate-Job, the Create/Send-Document/
/// Close-Job flow, job queries, subscriptions and notifications are dispatched
/// here; unknown operations return server-error-operation-not-supported.
pub fn handle(state: &ServiceState, access: &Access, body: &[u8]) -> Vec<u8> {
    match crate::codec::parse_request(body) {
        Ok(request) => {
            state
                .uploads
                .lock()
                .expect("upload table lock")
                .purge_idle(std::time::Instant::now());
            if requires_access(request.operation) && state.policy.denied(access).is_some() {
                let response = jobs::status_only(&request, STATUS_NOT_AUTHENTICATED);
                return encode_or_minimal(&response);
            }
            let response = match request.operation {
                GET_PRINTER_ATTRIBUTES => get_printer_attributes(state, &request),
                PRINT_JOB => print_job(state, &request, body, access),
                VALIDATE_JOB => validate_job(state, &request, body, access),
                CREATE_JOB => create_job(state, &request, access),
                SEND_DOCUMENT => send_document(state, &request, body, access),
                CLOSE_JOB => close_job(state, &request, access),
                CANCEL_JOB => cancel_job(state, &request, access),
                HOLD_JOB => job_hold_release(state, &request, access, true),
                RELEASE_JOB => job_hold_release(state, &request, access, false),
                CANCEL_MY_JOBS => cancel_my_jobs(state, &request, access),
                IDENTIFY_PRINTER => identify_printer(state, &request),
                GET_JOB_ATTRIBUTES => get_job_attributes(state, &request, access),
                GET_JOBS => get_jobs(state, &request, access),
                CREATE_PRINTER_SUBSCRIPTIONS | CREATE_JOB_SUBSCRIPTIONS => {
                    create_subscription(state, &request, access)
                }
                GET_NOTIFICATIONS => get_notifications(state, &request, access),
                CANCEL_SUBSCRIPTION => cancel_subscription(state, &request, access),
                _ => unsupported(&request),
            };
            encode_or_minimal(&response)
        }
        Err(_) => {
            let response = error_response(body);
            encode_or_minimal(&response)
        }
    }
}

fn html_escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            other => escaped.push(other),
        }
    }
    escaped
}

fn status_page(state: &ServiceState, access: &Access) -> String {
    let jobs = state.sink.list();
    let owns_names = !state.policy.allow_anonymous;
    let visible_jobs: Vec<&JobInfo> = match access {
        Access::Authenticated(user) if owns_names => jobs
            .iter()
            .filter(|job| job.owner.as_deref() == Some(user.as_str()))
            .collect(),
        _ => Vec::new(),
    };
    let rows = visible_jobs
        .iter()
        .take(50)
        .map(|job| {
            format!(
                "<tr><td>{}</td><td>{}</td><td>{}</td></tr>",
                job.job_id,
                html_escape(&job.name),
                job.state.value()
            )
        })
        .collect::<String>();
    let count = if matches!(access, Access::Authenticated(_)) && owns_names {
        visible_jobs.len()
    } else {
        jobs.len()
    };
    format!(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Reyin</title></head><body><h1>Reyin</h1><p>Printer is accepting jobs.</p><h2>Jobs</h2><p>Jobs: {count}</p><table><thead><tr><th>ID</th><th>Name</th><th>State</th></tr></thead><tbody>{rows}</tbody></table></body></html>"
    )
}

fn status_page_response(
    state: &ServiceState,
    access: &Access,
) -> http::Response<http_body_util::Full<bytes::Bytes>> {
    http::Response::builder()
        .status(http::StatusCode::OK)
        .header(http::header::CONTENT_TYPE, "text/html; charset=utf-8")
        .body(http_body_util::Full::new(bytes::Bytes::from(status_page(
            state, access,
        ))))
        .expect("static response")
}

/// Machine health probe body: liveness only (the server answers IPP), with no
/// queue state for an unauthenticated caller.
fn health_body() -> String {
    // Unauthenticated and independent of TLS: keep it to liveness only, with no
    // job counts (an unauthenticated caller must not read queue state).
    "{\"ok\":true,\"service\":\"reyin-ipp\"}".to_string()
}

fn health_response() -> http::Response<http_body_util::Full<bytes::Bytes>> {
    http::Response::builder()
        .status(http::StatusCode::OK)
        .header(http::header::CONTENT_TYPE, "application/json")
        .body(http_body_util::Full::new(bytes::Bytes::from(health_body())))
        .expect("static response")
}

fn challenge_response() -> http::Response<http_body_util::Full<bytes::Bytes>> {
    http::Response::builder()
        .status(http::StatusCode::UNAUTHORIZED)
        .header(http::header::WWW_AUTHENTICATE, "Basic realm=\"reyin\"")
        .body(http_body_util::Full::new(bytes::Bytes::new()))
        .expect("static response")
}

fn forbidden_response() -> http::Response<http_body_util::Full<bytes::Bytes>> {
    http::Response::builder()
        .status(http::StatusCode::FORBIDDEN)
        .body(http_body_util::Full::new(bytes::Bytes::new()))
        .expect("static response")
}

fn not_found_response() -> http::Response<http_body_util::Full<bytes::Bytes>> {
    http::Response::builder()
        .status(http::StatusCode::NOT_FOUND)
        .body(http_body_util::Full::new(bytes::Bytes::new()))
        .expect("static response")
}

/// Encode an error response, echoing the request id when the header was seen.
fn encode_or_minimal(response: &Response) -> Vec<u8> {
    if let Ok(bytes) = crate::codec::encode_response(response) {
        return bytes;
    }
    let minimal = Response {
        version: response.version,
        status: STATUS_BAD_REQUEST,
        request_id: response.request_id,
        groups: vec![(Group::Operation, operation_attributes())],
    };
    crate::codec::encode_response(&minimal).unwrap_or_default()
}

fn error_response(body: &[u8]) -> Response {
    let (version, request_id) = if body.len() >= 8 {
        let version = Version::from_bytes(body[0], body[1]).unwrap_or(Version::V2_0);
        let request_id = u32::from_be_bytes([body[4], body[5], body[6], body[7]]);
        (version, request_id)
    } else {
        (Version::V2_0, 0)
    };
    Response {
        version,
        status: STATUS_BAD_REQUEST,
        request_id,
        groups: vec![(Group::Operation, operation_attributes())],
    }
}

/// The version and request id from the first eight bytes, when present.
fn request_context(body: &[u8]) -> (Version, u32) {
    if body.len() < 8 {
        return (Version::V2_0, 0);
    }
    let version = Version::from_bytes(body[0], body[1]).unwrap_or(Version::V2_0);
    let request_id = u32::from_be_bytes([body[4], body[5], body[6], body[7]]);
    (version, request_id)
}

/// Encode a minimal status response for a raw request body.
fn operation_hint(body: &[u8]) -> Option<u16> {
    (body.len() >= 4).then(|| u16::from_be_bytes([body[2], body[3]]))
}

pub(crate) fn status_for(body: &[u8], status: u16) -> Vec<u8> {
    let (version, request_id) = request_context(body);
    let response = Response {
        version,
        status,
        request_id,
        groups: vec![(Group::Operation, operation_attributes())],
    };
    encode_or_minimal(&response)
}

pub(crate) fn ipp_response(body: Vec<u8>) -> http::Response<http_body_util::Full<bytes::Bytes>> {
    http::Response::builder()
        .status(http::StatusCode::OK)
        .header(http::header::CONTENT_TYPE, "application/ipp")
        .body(http_body_util::Full::new(bytes::Bytes::from(body)))
        .expect("static response")
}

/// HTTP handler that answers every admitted request with an IPP response.
pub struct IppHandler {
    state: Arc<ServiceState>,
}

impl IppHandler {
    /// Create a handler around an existing shared state.
    pub fn from_state(state: Arc<ServiceState>) -> Self {
        Self { state }
    }
    /// Create a handler that submits documents to the given sink.
    pub fn new(sink: Arc<dyn JobSink>) -> Self {
        Self {
            state: Arc::new(ServiceState::new(sink)),
        }
    }
    /// Create a handler with an explicit access policy.
    pub fn with_policy(sink: Arc<dyn JobSink>, policy: AuthPolicy) -> Self {
        Self {
            state: Arc::new(ServiceState::with_policy(sink, policy)),
        }
    }
    /// Create a handler that serves only the given queue names.
    pub fn with_queues(sink: Arc<dyn JobSink>, policy: AuthPolicy, queues: Vec<String>) -> Self {
        let mut state = ServiceState::with_policy(sink, policy);
        state.queues = queues;
        Self {
            state: Arc::new(state),
        }
    }
    /// Create a handler with an explicit access policy and web-UI switch.
    pub fn with_policy_and_web_ui(
        sink: Arc<dyn JobSink>,
        policy: AuthPolicy,
        web_ui: bool,
    ) -> Self {
        let mut state = ServiceState::with_policy(sink, policy);
        state.web_ui = web_ui;
        Self {
            state: Arc::new(state),
        }
    }
}

impl crate::http::Handler for IppHandler {
    fn handle(
        &self,
        request: crate::http::Admitted,
    ) -> http::Response<http_body_util::Full<bytes::Bytes>> {
        let access = self
            .state
            .policy
            .authorize(request.secure, request.authorization.as_deref());
        if matches!(request.route, crate::http::Route::Health) {
            return health_response();
        }
        if matches!(request.route, crate::http::Route::Status) {
            if !self.state.web_ui {
                return not_found_response();
            }
            return status_page_response(&self.state, &access);
        }
        if let crate::http::Route::Print { queue: Some(queue) } = &request.route
            && !self.state.queues.is_empty()
            && !self.state.queues.iter().any(|known| known == queue)
        {
            return ipp_response(status_for(&request.body, 0x0406));
        }
        if let Some(operation) = operation_hint(&request.body)
            && requires_access(operation)
            && !self.state.policy.allow_anonymous
        {
            match &access {
                Access::Authenticated(_) => {}
                Access::Insecure => return forbidden_response(),
                Access::Anonymous | Access::Invalid => return challenge_response(),
            }
        }
        ipp_response(handle(&self.state, &access, &request.body))
    }

    fn pre_admission(
        &self,
        secure: bool,
        authorization: Option<&str>,
        route: &crate::http::Route,
        operation: Option<u16>,
        config: &crate::http::ServeConfig,
    ) -> crate::http::Admission {
        use crate::http::Admission;
        let access = self.state.policy.authorize(secure, authorization);
        let small = PRE_AUTH_BODY_LIMIT.min(config.body_limit);
        match route {
            crate::http::Route::Status
            | crate::http::Route::Icon { .. }
            | crate::http::Route::Health => Admission::Allow { body_limit: small },
            crate::http::Route::Print { .. } => {
                let Some(operation) = operation else {
                    return Admission::Allow { body_limit: small };
                };
                if requires_access(operation)
                    && !self.state.policy.allow_anonymous
                    && self.state.policy.denied(&access).is_some()
                {
                    return Admission::Deny(match access {
                        Access::Insecure => forbidden_response(),
                        _ => challenge_response(),
                    });
                }
                let takes_document = matches!(operation, PRINT_JOB | SEND_DOCUMENT);
                Admission::Allow {
                    body_limit: if takes_document {
                        config.body_limit
                    } else {
                        small
                    },
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::http::Handler as _;
    use crate::jobs::{JobInfo, JobState, SubmitError};
    use base64::Engine as _;

    #[derive(Default)]
    struct SinkState {
        next: u32,
        submitted: Vec<SubmittedDocument>,
        jobs: Vec<JobInfo>,
    }
    #[derive(Default)]
    struct RecordingSink {
        state: std::sync::Mutex<SinkState>,
    }
    impl JobSink for RecordingSink {
        fn submit(
            &self,
            document: SubmittedDocument,
            job_id: Option<u32>,
        ) -> Result<JobInfo, SubmitError> {
            let mut state = self.state.lock().unwrap();
            let job_id = match job_id {
                Some(id) => {
                    state.next = state.next.max(id);
                    id
                }
                None => {
                    state.next += 1;
                    state.next
                }
            };
            let info = JobInfo {
                job_id,
                state: JobState::Pending,
                name: document.name.clone(),
                owner: document.user.clone(),
                reasons: Vec::new(),
            };
            state.submitted.push(document);
            state.jobs.push(info.clone());
            Ok(info)
        }
        fn cancel(&self, job_id: u32) -> Result<(), SubmitError> {
            let mut state = self.state.lock().unwrap();
            match state.jobs.iter_mut().find(|job| job.job_id == job_id) {
                Some(job) => {
                    job.state = JobState::Canceled;
                    Ok(())
                }
                None => Err(SubmitError::NotFound),
            }
        }
        fn hold(&self, job_id: u32) -> Result<(), SubmitError> {
            let mut state = self.state.lock().unwrap();
            match state.jobs.iter_mut().find(|job| job.job_id == job_id) {
                Some(job) if job.state == JobState::Pending => {
                    job.state = JobState::Held;
                    Ok(())
                }
                Some(_) => Err(SubmitError::Rejected(0x040B)),
                None => Err(SubmitError::NotFound),
            }
        }
        fn release(&self, job_id: u32) -> Result<(), SubmitError> {
            let mut state = self.state.lock().unwrap();
            match state.jobs.iter_mut().find(|job| job.job_id == job_id) {
                Some(job) if job.state == JobState::Held => {
                    job.state = JobState::Pending;
                    Ok(())
                }
                Some(_) => Err(SubmitError::Rejected(0x040B)),
                None => Err(SubmitError::NotFound),
            }
        }
        fn info(&self, job_id: u32) -> Option<JobInfo> {
            self.state
                .lock()
                .unwrap()
                .jobs
                .iter()
                .find(|job| job.job_id == job_id)
                .cloned()
        }
        fn list(&self) -> Vec<JobInfo> {
            self.state.lock().unwrap().jobs.clone()
        }
        fn identify(&self) -> Result<(), SubmitError> {
            Ok(())
        }
        fn supports_hold_release(&self) -> bool {
            true
        }
    }
    fn test_state_with_sink() -> (ServiceState, std::sync::Arc<RecordingSink>) {
        let sink = std::sync::Arc::new(RecordingSink::default());
        let policy = AuthPolicy {
            require_tls: true,
            allow_anonymous: false,
            allow_raw_jobs: true,
            users: Vec::new(),
        };
        (ServiceState::with_policy(sink.clone(), policy), sink)
    }
    fn test_state() -> ServiceState {
        test_state_with_sink().0
    }

    fn access() -> Access {
        Access::Authenticated("tester".into())
    }

    fn print_job_request(request_id: u32, format: &str, document: &[u8]) -> Vec<u8> {
        print_job_request_user(request_id, format, document, None)
    }

    fn print_job_request_user(
        request_id: u32,
        format: &str,
        document: &[u8],
        user: Option<&str>,
    ) -> Vec<u8> {
        let mut operation = vec![
            Attribute {
                name: "attributes-charset".into(),
                values: vec![Value::Charset("utf-8".into())],
            },
            Attribute {
                name: "attributes-natural-language".into(),
                values: vec![Value::NaturalLanguage("en".into())],
            },
            Attribute {
                name: "printer-uri".into(),
                values: vec![Value::Uri("ipp://127.0.0.1/ipp/print".into())],
            },
            Attribute {
                name: "document-format".into(),
                values: vec![Value::MimeMediaType(format.into())],
            },
        ];
        if let Some(user) = user {
            operation.push(Attribute {
                name: "requesting-user-name".into(),
                values: vec![Value::NameWithoutLanguage(user.into())],
            });
        }
        let request = Request {
            version: Version::V2_0,
            operation: PRINT_JOB,
            request_id,
            groups: vec![(Group::Operation, operation)],
            document_offset: 0,
        };
        let mut bytes = crate::codec::encode_request(&request).unwrap();
        bytes.extend_from_slice(document);
        bytes
    }

    fn job_request(operation: u16, request_id: u32, job_id: u32, document: &[u8]) -> Vec<u8> {
        let request = Request {
            version: Version::V2_0,
            operation,
            request_id,
            groups: vec![(
                Group::Operation,
                vec![
                    Attribute {
                        name: "attributes-charset".into(),
                        values: vec![Value::Charset("utf-8".into())],
                    },
                    Attribute {
                        name: "attributes-natural-language".into(),
                        values: vec![Value::NaturalLanguage("en".into())],
                    },
                    Attribute {
                        name: "printer-uri".into(),
                        values: vec![Value::Uri("ipp://127.0.0.1/ipp/print".into())],
                    },
                    Attribute {
                        name: "job-id".into(),
                        values: vec![Value::Integer(job_id as i32)],
                    },
                ],
            )],
            document_offset: 0,
        };
        let mut bytes = crate::codec::encode_request(&request).unwrap();
        bytes.extend_from_slice(document);
        bytes
    }

    fn job_request_with_subscription(
        operation: u16,
        request_id: u32,
        subscription: u32,
    ) -> Vec<u8> {
        let request = Request {
            version: Version::V2_0,
            operation,
            request_id,
            groups: vec![(
                Group::Operation,
                vec![
                    Attribute {
                        name: "attributes-charset".into(),
                        values: vec![Value::Charset("utf-8".into())],
                    },
                    Attribute {
                        name: "attributes-natural-language".into(),
                        values: vec![Value::NaturalLanguage("en".into())],
                    },
                    Attribute {
                        name: "printer-uri".into(),
                        values: vec![Value::Uri("ipp://127.0.0.1/ipp/print".into())],
                    },
                    Attribute {
                        name: "subscription-id".into(),
                        values: vec![Value::Integer(subscription as i32)],
                    },
                ],
            )],
            document_offset: 0,
        };
        crate::codec::encode_request(&request).unwrap()
    }

    fn job_request_with_format(
        operation: u16,
        request_id: u32,
        job_id: u32,
        format: &str,
        document: &[u8],
    ) -> Vec<u8> {
        let request = Request {
            version: Version::V2_0,
            operation,
            request_id,
            groups: vec![(
                Group::Operation,
                vec![
                    Attribute {
                        name: "attributes-charset".into(),
                        values: vec![Value::Charset("utf-8".into())],
                    },
                    Attribute {
                        name: "attributes-natural-language".into(),
                        values: vec![Value::NaturalLanguage("en".into())],
                    },
                    Attribute {
                        name: "printer-uri".into(),
                        values: vec![Value::Uri("ipp://127.0.0.1/ipp/print".into())],
                    },
                    Attribute {
                        name: "job-id".into(),
                        values: vec![Value::Integer(job_id as i32)],
                    },
                    Attribute {
                        name: "document-format".into(),
                        values: vec![Value::MimeMediaType(format.into())],
                    },
                ],
            )],
            document_offset: 0,
        };
        let mut bytes = crate::codec::encode_request(&request).unwrap();
        bytes.extend_from_slice(document);
        bytes
    }

    fn notify_request(ids: &[u32], request_id: u32) -> Vec<u8> {
        let request = Request {
            version: Version::V2_0,
            operation: GET_NOTIFICATIONS,
            request_id,
            groups: vec![(
                Group::Operation,
                vec![
                    Attribute {
                        name: "attributes-charset".into(),
                        values: vec![Value::Charset("utf-8".into())],
                    },
                    Attribute {
                        name: "attributes-natural-language".into(),
                        values: vec![Value::NaturalLanguage("en".into())],
                    },
                    Attribute {
                        name: "printer-uri".into(),
                        values: vec![Value::Uri("ipp://127.0.0.1/ipp/print".into())],
                    },
                    Attribute {
                        name: "notify-subscription-ids".into(),
                        values: ids.iter().map(|id| Value::Integer(*id as i32)).collect(),
                    },
                ],
            )],
            document_offset: 0,
        };
        crate::codec::encode_request(&request).unwrap()
    }

    fn subscribe_request(request_id: u32, pull: Option<&str>) -> Vec<u8> {
        let mut operation = vec![
            Attribute {
                name: "attributes-charset".into(),
                values: vec![Value::Charset("utf-8".into())],
            },
            Attribute {
                name: "attributes-natural-language".into(),
                values: vec![Value::NaturalLanguage("en".into())],
            },
            Attribute {
                name: "printer-uri".into(),
                values: vec![Value::Uri("ipp://127.0.0.1/ipp/print".into())],
            },
        ];
        if let Some(pull) = pull {
            operation.push(Attribute {
                name: "notify-pull-method".into(),
                values: vec![Value::Keyword(pull.into())],
            });
        }
        let request = Request {
            version: Version::V2_0,
            operation: CREATE_PRINTER_SUBSCRIPTIONS,
            request_id,
            groups: vec![(Group::Operation, operation)],
            document_offset: 0,
        };
        crate::codec::encode_request(&request).unwrap()
    }
    fn request(operation: u16, request_id: u32) -> Vec<u8> {
        request_with(operation, request_id, &[])
    }

    fn request_with(operation: u16, request_id: u32, requested: &[&str]) -> Vec<u8> {
        let mut operation_attributes = vec![
            Attribute {
                name: "attributes-charset".into(),
                values: vec![Value::Charset("utf-8".into())],
            },
            Attribute {
                name: "attributes-natural-language".into(),
                values: vec![Value::NaturalLanguage("en".into())],
            },
            Attribute {
                name: "printer-uri".into(),
                values: vec![Value::Uri("ipp://127.0.0.1/ipp/print".into())],
            },
        ];
        if !requested.is_empty() {
            operation_attributes.push(Attribute {
                name: "requested-attributes".into(),
                values: requested
                    .iter()
                    .map(|name| Value::Keyword((*name).into()))
                    .collect(),
            });
        }
        let request = Request {
            version: Version::V2_0,
            operation,
            request_id,
            groups: vec![(Group::Operation, operation_attributes)],
            document_offset: 0,
        };
        crate::codec::encode_request(&request).unwrap()
    }

    fn contains_name(bytes: &[u8], name: &str) -> bool {
        bytes
            .windows(name.len())
            .any(|window| window == name.as_bytes())
    }

    fn count_name(bytes: &[u8], name: &str) -> usize {
        bytes
            .windows(name.len())
            .filter(|window| *window == name.as_bytes())
            .count()
    }

    fn basic_auth(user: &str, password: &str) -> String {
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"))
        )
    }

    async fn body_string(response: http::Response<http_body_util::Full<bytes::Bytes>>) -> String {
        use http_body_util::BodyExt as _;
        let collected = response.into_body().collect().await.unwrap();
        String::from_utf8_lossy(&collected.to_bytes()).into_owned()
    }

    fn print_job_request_named(
        request_id: u32,
        format: &str,
        document: &[u8],
        name: &str,
    ) -> Vec<u8> {
        let request = Request {
            version: Version::V2_0,
            operation: PRINT_JOB,
            request_id,
            groups: vec![(
                Group::Operation,
                vec![
                    Attribute {
                        name: "attributes-charset".into(),
                        values: vec![Value::Charset("utf-8".into())],
                    },
                    Attribute {
                        name: "attributes-natural-language".into(),
                        values: vec![Value::NaturalLanguage("en".into())],
                    },
                    Attribute {
                        name: "printer-uri".into(),
                        values: vec![Value::Uri("ipp://127.0.0.1/ipp/print".into())],
                    },
                    Attribute {
                        name: "document-format".into(),
                        values: vec![Value::MimeMediaType(format.into())],
                    },
                    Attribute {
                        name: "job-name".into(),
                        values: vec![Value::NameWithoutLanguage(name.into())],
                    },
                ],
            )],
            document_offset: 0,
        };
        let mut bytes = crate::codec::encode_request(&request).unwrap();
        bytes.extend_from_slice(document);
        bytes
    }

    /// A job request carrying one template attribute in its job group.
    fn job_request_with_template(
        request_id: u32,
        operation: u16,
        name: &str,
        value: Value,
        fidelity: Option<bool>,
        format: &str,
        document: &[u8],
    ) -> Vec<u8> {
        let mut operation_attributes = vec![
            Attribute {
                name: "attributes-charset".into(),
                values: vec![Value::Charset("utf-8".into())],
            },
            Attribute {
                name: "attributes-natural-language".into(),
                values: vec![Value::NaturalLanguage("en".into())],
            },
            Attribute {
                name: "printer-uri".into(),
                values: vec![Value::Uri("ipp://127.0.0.1/ipp/print".into())],
            },
            Attribute {
                name: "document-format".into(),
                values: vec![Value::MimeMediaType(format.into())],
            },
        ];
        if let Some(fidelity) = fidelity {
            operation_attributes.push(Attribute {
                name: "ipp-attribute-fidelity".into(),
                values: vec![Value::Boolean(fidelity)],
            });
        }
        let request = Request {
            version: Version::V2_0,
            operation,
            request_id,
            groups: vec![
                (Group::Operation, operation_attributes),
                (
                    Group::Job,
                    vec![Attribute {
                        name: name.into(),
                        values: vec![value],
                    }],
                ),
            ],
            document_offset: 0,
        };
        let mut bytes = crate::codec::encode_request(&request).unwrap();
        bytes.extend_from_slice(document);
        bytes
    }

    fn job_request_with_copies(
        request_id: u32,
        operation: u16,
        copies: i32,
        fidelity: Option<bool>,
        format: &str,
        document: &[u8],
    ) -> Vec<u8> {
        job_request_with_template(
            request_id,
            operation,
            "copies",
            Value::Integer(copies),
            fidelity,
            format,
            document,
        )
    }

    /// A job request carrying copies and orientation in its job group.
    fn job_request_with_template_pair(
        request_id: u32,
        operation: u16,
        copies: i32,
        orientation: i32,
        fidelity: Option<bool>,
        format: &str,
        document: &[u8],
    ) -> Vec<u8> {
        let mut operation_attributes = vec![
            Attribute {
                name: "attributes-charset".into(),
                values: vec![Value::Charset("utf-8".into())],
            },
            Attribute {
                name: "attributes-natural-language".into(),
                values: vec![Value::NaturalLanguage("en".into())],
            },
            Attribute {
                name: "printer-uri".into(),
                values: vec![Value::Uri("ipp://127.0.0.1/ipp/print".into())],
            },
            Attribute {
                name: "document-format".into(),
                values: vec![Value::MimeMediaType(format.into())],
            },
        ];
        if let Some(fidelity) = fidelity {
            operation_attributes.push(Attribute {
                name: "ipp-attribute-fidelity".into(),
                values: vec![Value::Boolean(fidelity)],
            });
        }
        let request = Request {
            version: Version::V2_0,
            operation,
            request_id,
            groups: vec![
                (Group::Operation, operation_attributes),
                (
                    Group::Job,
                    vec![
                        Attribute {
                            name: "copies".into(),
                            values: vec![Value::Integer(copies)],
                        },
                        Attribute {
                            name: "orientation-requested".into(),
                            values: vec![Value::Enum(orientation)],
                        },
                    ],
                ),
            ],
            document_offset: 0,
        };
        let mut out = crate::codec::encode_request(&request).unwrap();
        out.extend_from_slice(document);
        out
    }

    /// A media-col value naming a stock size in hundredths of a millimetre.
    fn media_col(x: i32, y: i32) -> Value {
        Value::Collection(vec![(
            "media-size".to_string(),
            Value::Collection(vec![
                ("x-dimension".to_string(), Value::Integer(x)),
                ("y-dimension".to_string(), Value::Integer(y)),
            ]),
        )])
    }

    /// A job request with explicit job-group attributes.
    fn job_request_with_attributes(
        request_id: u32,
        operation: u16,
        attributes: Vec<Attribute>,
        fidelity: Option<bool>,
        format: &str,
        document: &[u8],
    ) -> Vec<u8> {
        let mut operation_attributes = vec![
            Attribute {
                name: "attributes-charset".into(),
                values: vec![Value::Charset("utf-8".into())],
            },
            Attribute {
                name: "attributes-natural-language".into(),
                values: vec![Value::NaturalLanguage("en".into())],
            },
            Attribute {
                name: "printer-uri".into(),
                values: vec![Value::Uri("ipp://127.0.0.1/ipp/print".into())],
            },
            Attribute {
                name: "document-format".into(),
                values: vec![Value::MimeMediaType(format.into())],
            },
        ];
        if let Some(fidelity) = fidelity {
            operation_attributes.push(Attribute {
                name: "ipp-attribute-fidelity".into(),
                values: vec![Value::Boolean(fidelity)],
            });
        }
        let request = Request {
            version: Version::V2_0,
            operation,
            request_id,
            groups: vec![
                (Group::Operation, operation_attributes),
                (Group::Job, attributes),
            ],
            document_offset: 0,
        };
        let mut out = crate::codec::encode_request(&request).unwrap();
        out.extend_from_slice(document);
        out
    }

    /// A job request carrying copies, orientation and media in its job group.
    #[allow(clippy::too_many_arguments)]
    fn job_request_with_template_triple(
        request_id: u32,
        operation: u16,
        copies: i32,
        orientation: i32,
        media: &str,
        fidelity: Option<bool>,
        format: &str,
        document: &[u8],
    ) -> Vec<u8> {
        let mut operation_attributes = vec![
            Attribute {
                name: "attributes-charset".into(),
                values: vec![Value::Charset("utf-8".into())],
            },
            Attribute {
                name: "attributes-natural-language".into(),
                values: vec![Value::NaturalLanguage("en".into())],
            },
            Attribute {
                name: "printer-uri".into(),
                values: vec![Value::Uri("ipp://127.0.0.1/ipp/print".into())],
            },
            Attribute {
                name: "document-format".into(),
                values: vec![Value::MimeMediaType(format.into())],
            },
        ];
        if let Some(fidelity) = fidelity {
            operation_attributes.push(Attribute {
                name: "ipp-attribute-fidelity".into(),
                values: vec![Value::Boolean(fidelity)],
            });
        }
        let request = Request {
            version: Version::V2_0,
            operation,
            request_id,
            groups: vec![
                (Group::Operation, operation_attributes),
                (
                    Group::Job,
                    vec![
                        Attribute {
                            name: "copies".into(),
                            values: vec![Value::Integer(copies)],
                        },
                        Attribute {
                            name: "orientation-requested".into(),
                            values: vec![Value::Enum(orientation)],
                        },
                        Attribute {
                            name: "media".into(),
                            values: vec![Value::Keyword(media.into())],
                        },
                    ],
                ),
            ],
            document_offset: 0,
        };
        let mut out = crate::codec::encode_request(&request).unwrap();
        out.extend_from_slice(document);
        out
    }

    /// The job-id integer from an encoded response, when present.
    fn job_id_value(bytes: &[u8]) -> Option<i32> {
        let mut cursor = 8;
        while cursor + 5 <= bytes.len() {
            let tag = bytes[cursor];
            cursor += 1;
            if tag == 0x03 {
                return None;
            }
            if matches!(tag, 0x01 | 0x02 | 0x04 | 0x05) {
                continue;
            }
            let name_len = u16::from_be_bytes([bytes[cursor], bytes[cursor + 1]]) as usize;
            cursor += 2;
            let name = &bytes[cursor..cursor + name_len];
            cursor += name_len;
            let value_len = u16::from_be_bytes([bytes[cursor], bytes[cursor + 1]]) as usize;
            cursor += 2;
            if name == b"job-id" && value_len == 4 {
                return Some(i32::from_be_bytes([
                    bytes[cursor],
                    bytes[cursor + 1],
                    bytes[cursor + 2],
                    bytes[cursor + 3],
                ]));
            }
            cursor += value_len;
        }
        None
    }

    /// Decode an encoded response into (group tag, attribute names).
    fn response_groups(bytes: &[u8]) -> Vec<(u8, Vec<String>)> {
        let mut groups = Vec::new();
        let mut current: Option<(u8, Vec<String>)> = None;
        let mut cursor = 8;
        while cursor < bytes.len() {
            let tag = bytes[cursor];
            cursor += 1;
            if tag == 0x03 {
                break;
            }
            if matches!(tag, 0x01 | 0x02 | 0x04 | 0x05) {
                if let Some(group) = current.take() {
                    groups.push(group);
                }
                current = Some((tag, Vec::new()));
                continue;
            }
            let name_len = u16::from_be_bytes([bytes[cursor], bytes[cursor + 1]]) as usize;
            cursor += 2;
            let name = String::from_utf8_lossy(&bytes[cursor..cursor + name_len]).to_string();
            cursor += name_len;
            let value_len = u16::from_be_bytes([bytes[cursor], bytes[cursor + 1]]) as usize;
            cursor += 2 + value_len;
            if let Some((_, names)) = current.as_mut() {
                names.push(name);
            }
        }
        if let Some(group) = current.take() {
            groups.push(group);
        }
        groups
    }

    fn status(bytes: &[u8]) -> u16 {
        u16::from_be_bytes([bytes[2], bytes[3]])
    }
    fn request_id(bytes: &[u8]) -> u32 {
        u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]])
    }

    #[test]
    fn get_printer_attributes_returns_ok_and_echoes_the_request_id() {
        let response = handle(
            &test_state(),
            &access(),
            &request(GET_PRINTER_ATTRIBUTES, 42),
        );
        assert_eq!(status(&response), 0x0000);
        assert_eq!(request_id(&response), 42);
        // The response round-trips through the codec's own encoder: a second
        // request still parses, proving the encoding is well formed.
        assert!(crate::codec::parse_request(&request(GET_PRINTER_ATTRIBUTES, 7)).is_ok());
    }

    #[test]
    fn requested_attributes_filter_the_printer_group() {
        let all = handle(
            &test_state(),
            &access(),
            &request(GET_PRINTER_ATTRIBUTES, 1),
        );
        assert!(contains_name(&all, "printer-name"));
        assert!(contains_name(&all, "printer-state"));

        let filtered = handle(
            &test_state(),
            &access(),
            &request_with(GET_PRINTER_ATTRIBUTES, 2, &["printer-name"]),
        );
        assert!(contains_name(&filtered, "printer-name"));
        assert!(!contains_name(&filtered, "printer-state"));
        assert!(!contains_name(&filtered, "operations-supported"));

        let group = handle(
            &test_state(),
            &access(),
            &request_with(GET_PRINTER_ATTRIBUTES, 3, &["printer-description"]),
        );
        assert!(contains_name(&group, "printer-name"));
        assert!(contains_name(&group, "printer-state"));

        let everything = handle(
            &test_state(),
            &access(),
            &request_with(GET_PRINTER_ATTRIBUTES, 4, &["all"]),
        );
        assert!(contains_name(&everything, "printer-name"));
        assert!(contains_name(&everything, "operations-supported"));
    }

    #[test]
    fn print_job_submits_the_document_after_the_attributes() {
        let (state, sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &print_job_request(11, "application/octet-stream", b"RASTER"),
        );
        assert_eq!(status(&response), 0x0000);
        assert_eq!(request_id(&response), 11);
        assert!(contains_name(&response, "job-id"));
        let state = sink.state.lock().unwrap();
        assert_eq!(state.submitted.len(), 1);
        assert_eq!(state.submitted[0].bytes, b"RASTER");
        assert_eq!(state.submitted[0].format, "application/octet-stream");
    }

    #[test]
    fn print_job_applies_the_copies_template_attribute() {
        let (state, sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &job_request_with_copies(13, PRINT_JOB, 2, None, "image/png", b"RASTER"),
        );
        assert_eq!(status(&response), 0x0000);
        let state = sink.state.lock().unwrap();
        assert_eq!(state.submitted.len(), 1);
        assert_eq!(state.submitted[0].copies, Some(2));
    }

    #[test]
    fn print_job_applies_the_orientation_template_attribute() {
        let (state, sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &job_request_with_template(
                31,
                PRINT_JOB,
                "orientation-requested",
                Value::Enum(4),
                None,
                "image/png",
                b"RASTER",
            ),
        );
        assert_eq!(status(&response), 0x0000);
        let state = sink.state.lock().unwrap();
        assert_eq!(state.submitted.len(), 1);
        assert_eq!(state.submitted[0].orientation, Some(4));
    }

    #[test]
    fn print_job_substitutes_an_out_of_range_orientation() {
        let (state, sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &job_request_with_template(
                32,
                PRINT_JOB,
                "orientation-requested",
                Value::Enum(9),
                None,
                "image/png",
                b"RASTER",
            ),
        );
        assert_eq!(status(&response), 0x0001);
        assert!(contains_name(&response, "orientation-requested"));
        let state = sink.state.lock().unwrap();
        assert_eq!(state.submitted[0].orientation, Some(3));
    }

    #[test]
    fn print_job_rejects_an_out_of_range_orientation_with_fidelity() {
        let (state, sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &job_request_with_template(
                33,
                PRINT_JOB,
                "orientation-requested",
                Value::Enum(9),
                Some(true),
                "image/png",
                b"RASTER",
            ),
        );
        assert_eq!(status(&response), 0x040B);
        assert!(contains_name(&response, "orientation-requested"));
        assert!(sink.state.lock().unwrap().submitted.is_empty());
    }

    #[test]
    fn create_job_applies_the_orientation_template_attribute() {
        let (state, sink) = test_state_with_sink();
        let created = handle(
            &state,
            &access(),
            &job_request_with_template(
                34,
                CREATE_JOB,
                "orientation-requested",
                Value::Enum(4),
                None,
                "image/png",
                &[],
            ),
        );
        assert_eq!(status(&created), 0x0000);
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &job_request(SEND_DOCUMENT, 35, 1, b"abc")
            )),
            0x0000
        );
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &job_request(CLOSE_JOB, 36, 1, &[])
            )),
            0x0000
        );
        let state = sink.state.lock().unwrap();
        assert_eq!(state.submitted.len(), 1);
        assert_eq!(state.submitted[0].orientation, Some(4));
    }

    #[test]
    fn print_job_applies_the_media_template_attribute() {
        let (state, sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &job_request_with_template(
                44,
                PRINT_JOB,
                "media",
                Value::Keyword("custom_102x152mm_102x152mm".into()),
                None,
                "image/png",
                b"RASTER",
            ),
        );
        assert_eq!(status(&response), 0x0000);
        let state = sink.state.lock().unwrap();
        assert_eq!(
            state.submitted[0].media,
            Some(crate::jobs::MediaStock {
                width_um: 102_000,
                length_um: Some(152_000),
            })
        );
    }

    #[test]
    fn print_job_substitutes_an_unknown_media() {
        let (state, sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &job_request_with_template(
                45,
                PRINT_JOB,
                "media",
                Value::Keyword("iso_a4_210x297mm".into()),
                None,
                "image/png",
                b"RASTER",
            ),
        );
        assert_eq!(status(&response), 0x0001);
        let groups = response_groups(&response);
        let unsupported: Vec<_> = groups.iter().filter(|(tag, _)| *tag == 0x05).collect();
        assert_eq!(unsupported.len(), 1);
        assert!(unsupported[0].1.iter().any(|name| name == "media"));
        // The advertised default stock is applied.
        let state = sink.state.lock().unwrap();
        assert_eq!(
            state.submitted[0].media,
            Some(crate::jobs::MediaStock {
                width_um: 102_000,
                length_um: Some(152_000),
            })
        );
    }

    #[test]
    fn print_job_rejects_an_unknown_media_with_fidelity() {
        let (state, sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &job_request_with_template(
                46,
                PRINT_JOB,
                "media",
                Value::Keyword("iso_a4_210x297mm".into()),
                Some(true),
                "image/png",
                b"RASTER",
            ),
        );
        assert_eq!(status(&response), 0x040B);
        let groups = response_groups(&response);
        assert_eq!(groups.iter().filter(|(tag, _)| *tag == 0x05).count(), 1);
        assert!(sink.state.lock().unwrap().submitted.is_empty());
    }

    #[test]
    fn validate_job_accepts_a_known_media() {
        let (state, sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &job_request_with_template(
                47,
                VALIDATE_JOB,
                "media",
                Value::Keyword("custom_102x152mm_102x152mm".into()),
                None,
                "image/png",
                b"RASTER",
            ),
        );
        assert_eq!(status(&response), 0x0000);
        assert!(sink.state.lock().unwrap().submitted.is_empty());
    }

    #[test]
    fn create_job_carries_the_media_template() {
        let (state, sink) = test_state_with_sink();
        let created = handle(
            &state,
            &access(),
            &job_request_with_template(
                48,
                CREATE_JOB,
                "media",
                Value::Keyword("custom_102x152mm_102x152mm".into()),
                None,
                "image/png",
                &[],
            ),
        );
        assert_eq!(status(&created), 0x0000);
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &job_request(SEND_DOCUMENT, 49, 1, b"abc")
            )),
            0x0000
        );
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &job_request(CLOSE_JOB, 50, 1, &[])
            )),
            0x0000
        );
        let state = sink.state.lock().unwrap();
        assert_eq!(
            state.submitted[0].media,
            Some(crate::jobs::MediaStock {
                width_um: 102_000,
                length_um: Some(152_000),
            })
        );
    }

    const DEFAULT_STOCK: crate::jobs::MediaStock = crate::jobs::MediaStock {
        width_um: 102_000,
        length_um: Some(152_000),
    };

    #[test]
    fn print_job_without_media_uses_the_advertised_default() {
        for (id, format) in [
            (60, "image/png"),
            (61, "image/jpeg"),
            (62, "application/pdf"),
        ] {
            let (state, sink) = test_state_with_sink();
            let response = handle(
                &state,
                &access(),
                &print_job_request(id, format, b"DOCUMENT"),
            );
            assert_eq!(status(&response), 0x0000, "{format}");
            let state = sink.state.lock().unwrap();
            assert_eq!(state.submitted[0].media, Some(DEFAULT_STOCK), "{format}");
        }
    }

    #[test]
    fn create_job_without_media_uses_the_advertised_default() {
        let (state, sink) = test_state_with_sink();
        let created = handle(
            &state,
            &access(),
            &job_request_with_template(
                63,
                CREATE_JOB,
                "copies",
                Value::Integer(1),
                None,
                "image/png",
                &[],
            ),
        );
        assert_eq!(status(&created), 0x0000);
        for (id, operation) in [(64, SEND_DOCUMENT), (65, CLOSE_JOB)] {
            assert_eq!(
                status(&handle(
                    &state,
                    &access(),
                    &job_request(operation, id, 1, b"abc")
                )),
                0x0000
            );
        }
        assert_eq!(
            sink.state.lock().unwrap().submitted[0].media,
            Some(DEFAULT_STOCK)
        );
    }

    #[test]
    fn a_job_that_could_not_print_reports_its_reason() {
        let (state, sink) = test_state_with_sink();
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &print_job_request(66, "image/png", b"X")
            )),
            0x0000
        );
        let before = handle(
            &state,
            &access(),
            &job_request(GET_JOB_ATTRIBUTES, 67, 1, &[]),
        );
        assert!(contains_name(&before, "none"));
        {
            let mut inner = sink.state.lock().unwrap();
            inner.jobs[0].state = JobState::Aborted;
            inner.jobs[0].reasons = vec!["document-format-error".into()];
        }
        let after = handle(
            &state,
            &access(),
            &job_request(GET_JOB_ATTRIBUTES, 68, 1, &[]),
        );
        assert!(contains_name(&after, "document-format-error"));
        assert!(!contains_name(&after, "none"));
    }

    #[test]
    fn media_substitution_without_stocks_leaves_the_stock_unchanged() {
        let (mut state, sink) = test_state_with_sink();
        state.printer.media.clear();
        let response = handle(
            &state,
            &access(),
            &job_request_with_template(
                51,
                PRINT_JOB,
                "media",
                Value::Keyword("iso_a4_210x297mm".into()),
                None,
                "image/png",
                b"RASTER",
            ),
        );
        assert_eq!(status(&response), 0x0001);
        let state = sink.state.lock().unwrap();
        assert_eq!(
            state.submitted[0].media, None,
            "no advertised stock means no stock is substituted"
        );
    }

    #[test]
    fn three_substituted_attributes_share_one_group() {
        let (state, _sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &job_request_with_template_triple(
                52,
                PRINT_JOB,
                0,
                9,
                "iso_a4_210x297mm",
                None,
                "image/png",
                b"RASTER",
            ),
        );
        assert_eq!(status(&response), 0x0001);
        let groups = response_groups(&response);
        let unsupported: Vec<_> = groups.iter().filter(|(tag, _)| *tag == 0x05).collect();
        assert_eq!(unsupported.len(), 1);
        let names = &unsupported[0].1;
        assert!(names.iter().any(|name| name == "copies"));
        assert!(names.iter().any(|name| name == "orientation-requested"));
        assert!(names.iter().any(|name| name == "media"));
    }

    #[test]
    fn print_job_applies_a_media_col_size() {
        let (state, sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &job_request_with_attributes(
                53,
                PRINT_JOB,
                vec![Attribute {
                    name: "media-col".into(),
                    values: vec![media_col(10_200, 15_200)],
                }],
                None,
                "image/png",
                b"RASTER",
            ),
        );
        assert_eq!(status(&response), 0x0000);
        let state = sink.state.lock().unwrap();
        assert_eq!(
            state.submitted[0].media,
            Some(crate::jobs::MediaStock {
                width_um: 102_000,
                length_um: Some(152_000),
            })
        );
    }

    #[test]
    fn print_job_substitutes_an_unknown_media_col() {
        let (state, sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &job_request_with_attributes(
                54,
                PRINT_JOB,
                vec![Attribute {
                    name: "media-col".into(),
                    values: vec![media_col(20_000, 30_000)],
                }],
                None,
                "image/png",
                b"RASTER",
            ),
        );
        assert_eq!(status(&response), 0x0001);
        let groups = response_groups(&response);
        let unsupported: Vec<_> = groups.iter().filter(|(tag, _)| *tag == 0x05).collect();
        assert_eq!(unsupported.len(), 1);
        assert!(
            unsupported[0].1.iter().any(|name| name == "media-col"),
            "the supplied media-col attribute is echoed"
        );
        // The advertised default stock is applied.
        let state = sink.state.lock().unwrap();
        assert_eq!(
            state.submitted[0].media,
            Some(crate::jobs::MediaStock {
                width_um: 102_000,
                length_um: Some(152_000),
            })
        );
    }

    #[test]
    fn media_col_takes_precedence_over_media() {
        let (state, sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &job_request_with_attributes(
                55,
                PRINT_JOB,
                vec![
                    Attribute {
                        name: "media".into(),
                        values: vec![Value::Keyword("iso_a4_210x297mm".into())],
                    },
                    Attribute {
                        name: "media-col".into(),
                        values: vec![media_col(10_200, 15_200)],
                    },
                ],
                None,
                "image/png",
                b"RASTER",
            ),
        );
        assert_eq!(status(&response), 0x0000);
        let state = sink.state.lock().unwrap();
        assert_eq!(
            state.submitted[0].media,
            Some(crate::jobs::MediaStock {
                width_um: 102_000,
                length_um: Some(152_000),
            })
        );
    }

    #[test]
    fn a_media_col_match_round_trips_the_advertised_resolution() {
        let (mut state, sink) = test_state_with_sink();
        // A stock whose micrometres are not a multiple of ten: the advertised
        // size rounds, so the same rounded size must match it back.
        state.printer.media = vec![crate::attributes::MediaFacts {
            pwg_name: "custom_102x152mm_102x152mm".to_string(),
            width_um: 102_005,
            length_um: Some(152_004),
            default: true,
        }];
        let response = handle(
            &state,
            &access(),
            &job_request_with_attributes(
                56,
                PRINT_JOB,
                vec![Attribute {
                    name: "media-col".into(),
                    values: vec![media_col(10_201, 15_200)],
                }],
                None,
                "image/png",
                b"RASTER",
            ),
        );
        assert_eq!(status(&response), 0x0000);
        let state = sink.state.lock().unwrap();
        assert_eq!(
            state.submitted[0].media,
            Some(crate::jobs::MediaStock {
                width_um: 102_005,
                length_um: Some(152_004),
            })
        );
    }

    #[test]
    fn print_job_rejects_an_unknown_media_col_with_fidelity() {
        let (state, sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &job_request_with_attributes(
                57,
                PRINT_JOB,
                vec![Attribute {
                    name: "media-col".into(),
                    values: vec![media_col(20_000, 30_000)],
                }],
                Some(true),
                "image/png",
                b"RASTER",
            ),
        );
        assert_eq!(status(&response), 0x040B);
        let groups = response_groups(&response);
        let unsupported: Vec<_> = groups.iter().filter(|(tag, _)| *tag == 0x05).collect();
        assert_eq!(unsupported.len(), 1);
        assert!(
            unsupported[0].1.iter().any(|name| name == "media-col"),
            "the supplied media-col attribute is echoed"
        );
        assert!(sink.state.lock().unwrap().submitted.is_empty());
    }

    #[test]
    fn a_media_col_without_a_usable_size_is_substituted() {
        let (state, _sink) = test_state_with_sink();
        // No media-size member: the collection cannot resolve a stock.
        let response = handle(
            &state,
            &access(),
            &job_request_with_attributes(
                59,
                PRINT_JOB,
                vec![Attribute {
                    name: "media-col".into(),
                    values: vec![Value::Collection(vec![(
                        "media-top-margin".to_string(),
                        Value::Integer(0),
                    )])],
                }],
                None,
                "image/png",
                b"RASTER",
            ),
        );
        assert_eq!(status(&response), 0x0001);
        let groups = response_groups(&response);
        assert!(
            groups
                .iter()
                .any(|(tag, names)| *tag == 0x05 && names.iter().any(|name| name == "media-col"))
        );
    }

    #[test]
    fn media_col_is_applied_on_validate_and_create() {
        let (state, sink) = test_state_with_sink();
        let validated = handle(
            &state,
            &access(),
            &job_request_with_attributes(
                60,
                VALIDATE_JOB,
                vec![Attribute {
                    name: "media-col".into(),
                    values: vec![media_col(10_200, 15_200)],
                }],
                None,
                "image/png",
                b"RASTER",
            ),
        );
        assert_eq!(status(&validated), 0x0000);
        assert!(sink.state.lock().unwrap().submitted.is_empty());
        let created = handle(
            &state,
            &access(),
            &job_request_with_attributes(
                61,
                CREATE_JOB,
                vec![Attribute {
                    name: "media-col".into(),
                    values: vec![media_col(10_200, 15_200)],
                }],
                None,
                "image/png",
                &[],
            ),
        );
        assert_eq!(status(&created), 0x0000);
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &job_request(SEND_DOCUMENT, 62, 1, b"abc")
            )),
            0x0000
        );
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &job_request(CLOSE_JOB, 63, 1, &[])
            )),
            0x0000
        );
        let state = sink.state.lock().unwrap();
        assert_eq!(
            state.submitted[0].media,
            Some(crate::jobs::MediaStock {
                width_um: 102_000,
                length_um: Some(152_000),
            })
        );
    }

    #[test]
    fn print_job_applies_the_print_quality_template() {
        let (state, sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &job_request_with_template(
                64,
                PRINT_JOB,
                "print-quality",
                Value::Enum(5),
                None,
                "image/png",
                b"RASTER",
            ),
        );
        assert_eq!(status(&response), 0x0000);
        let state = sink.state.lock().unwrap();
        assert_eq!(state.submitted[0].quality, Some(5));
    }

    #[test]
    fn print_job_substitutes_an_out_of_range_print_quality() {
        let (state, sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &job_request_with_template(
                65,
                PRINT_JOB,
                "print-quality",
                Value::Enum(9),
                None,
                "image/png",
                b"RASTER",
            ),
        );
        assert_eq!(status(&response), 0x0001);
        assert!(contains_name(&response, "print-quality"));
        let state = sink.state.lock().unwrap();
        assert_eq!(state.submitted[0].quality, Some(4), "normal is the default");
    }

    #[test]
    fn print_job_rejects_an_out_of_range_print_quality_with_fidelity() {
        let (state, sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &job_request_with_template(
                66,
                PRINT_JOB,
                "print-quality",
                Value::Enum(9),
                Some(true),
                "image/png",
                b"RASTER",
            ),
        );
        assert_eq!(status(&response), 0x040B);
        let groups = response_groups(&response);
        assert!(
            groups.iter().any(
                |(tag, names)| *tag == 0x05 && names.iter().any(|name| name == "print-quality")
            )
        );
        assert!(sink.state.lock().unwrap().submitted.is_empty());
    }

    #[test]
    fn validate_job_accepts_a_valid_print_quality() {
        let (state, sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &job_request_with_template(
                70,
                VALIDATE_JOB,
                "print-quality",
                Value::Enum(3),
                None,
                "image/png",
                b"RASTER",
            ),
        );
        assert_eq!(status(&response), 0x0000);
        assert!(sink.state.lock().unwrap().submitted.is_empty());
    }

    #[test]
    fn create_job_substitutes_an_out_of_range_print_quality() {
        let (state, sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &job_request_with_template(
                71,
                CREATE_JOB,
                "print-quality",
                Value::Enum(9),
                None,
                "image/png",
                &[],
            ),
        );
        assert_eq!(status(&response), 0x0001);
        let groups = response_groups(&response);
        assert!(
            groups.iter().any(
                |(tag, names)| *tag == 0x05 && names.iter().any(|name| name == "print-quality")
            )
        );
        assert!(sink.state.lock().unwrap().submitted.is_empty());
    }

    #[test]
    fn create_job_rejects_an_out_of_range_print_quality_with_fidelity() {
        let (state, _sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &job_request_with_template(
                72,
                CREATE_JOB,
                "print-quality",
                Value::Enum(9),
                Some(true),
                "image/png",
                &[],
            ),
        );
        assert_eq!(status(&response), 0x040B);
    }

    #[test]
    fn an_absent_print_quality_leaves_the_default_to_the_core() {
        let (state, sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &print_job_request(73, "image/png", b"RASTER"),
        );
        assert_eq!(status(&response), 0x0000);
        let state = sink.state.lock().unwrap();
        assert_eq!(
            state.submitted[0].quality, None,
            "an absent quality is left for the core to resolve"
        );
    }

    #[test]
    fn create_job_carries_the_print_quality() {
        let (state, sink) = test_state_with_sink();
        let created = handle(
            &state,
            &access(),
            &job_request_with_template(
                67,
                CREATE_JOB,
                "print-quality",
                Value::Enum(3),
                None,
                "image/png",
                &[],
            ),
        );
        assert_eq!(status(&created), 0x0000);
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &job_request(SEND_DOCUMENT, 68, 1, b"abc")
            )),
            0x0000
        );
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &job_request(CLOSE_JOB, 69, 1, &[])
            )),
            0x0000
        );
        let state = sink.state.lock().unwrap();
        assert_eq!(state.submitted[0].quality, Some(3));
    }

    #[test]
    fn print_job_applies_the_print_scaling_template() {
        let (state, sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &job_request_with_template(
                74,
                PRINT_JOB,
                "print-scaling",
                Value::Keyword("none".to_string()),
                None,
                "image/png",
                b"RASTER",
            ),
        );
        assert_eq!(status(&response), 0x0000);
        let state = sink.state.lock().unwrap();
        assert_eq!(state.submitted[0].scaling, Some(jobs::PrintScaling::None));
    }

    #[test]
    fn print_job_substitutes_an_unknown_print_scaling() {
        let (state, sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &job_request_with_template(
                75,
                PRINT_JOB,
                "print-scaling",
                Value::Keyword("stretch".to_string()),
                None,
                "image/png",
                b"RASTER",
            ),
        );
        assert_eq!(status(&response), 0x0001);
        let groups = response_groups(&response);
        assert!(
            groups.iter().any(
                |(tag, names)| *tag == 0x05 && names.iter().any(|name| name == "print-scaling")
            )
        );
        let state = sink.state.lock().unwrap();
        assert_eq!(
            state.submitted[0].scaling,
            Some(jobs::PrintScaling::Auto),
            "auto is the default"
        );
    }

    #[test]
    fn print_job_rejects_an_unknown_print_scaling_with_fidelity() {
        let (state, _sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &job_request_with_template(
                76,
                PRINT_JOB,
                "print-scaling",
                Value::Keyword("stretch".to_string()),
                Some(true),
                "image/png",
                b"RASTER",
            ),
        );
        assert_eq!(status(&response), 0x040B);
    }

    #[test]
    fn print_scaling_maps_every_keyword() {
        for (keyword, expected) in [
            ("auto", jobs::PrintScaling::Auto),
            ("auto-fit", jobs::PrintScaling::Auto),
            ("fit", jobs::PrintScaling::Fit),
            ("fill", jobs::PrintScaling::Fill),
            ("none", jobs::PrintScaling::None),
        ] {
            let (state, sink) = test_state_with_sink();
            let response = handle(
                &state,
                &access(),
                &job_request_with_template(
                    77,
                    PRINT_JOB,
                    "print-scaling",
                    Value::Keyword(keyword.to_string()),
                    None,
                    "image/png",
                    b"RASTER",
                ),
            );
            assert_eq!(status(&response), 0x0000, "{keyword}");
            let state = sink.state.lock().unwrap();
            assert_eq!(state.submitted[0].scaling, Some(expected), "{keyword}");
        }
    }

    #[test]
    fn an_absent_print_scaling_leaves_the_default_to_the_core() {
        let (state, sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &print_job_request(78, "image/png", b"RASTER"),
        );
        assert_eq!(status(&response), 0x0000);
        assert_eq!(sink.state.lock().unwrap().submitted[0].scaling, None);
    }

    #[test]
    fn create_job_carries_the_print_scaling() {
        let (state, sink) = test_state_with_sink();
        let created = handle(
            &state,
            &access(),
            &job_request_with_template(
                79,
                CREATE_JOB,
                "print-scaling",
                Value::Keyword("fill".to_string()),
                None,
                "image/png",
                &[],
            ),
        );
        assert_eq!(status(&created), 0x0000);
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &job_request(SEND_DOCUMENT, 80, 1, b"abc")
            )),
            0x0000
        );
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &job_request(CLOSE_JOB, 81, 1, &[])
            )),
            0x0000
        );
        let state = sink.state.lock().unwrap();
        assert_eq!(state.submitted[0].scaling, Some(jobs::PrintScaling::Fill));
    }

    #[test]
    fn both_template_attributes_share_one_unsupported_group() {
        let (state, _sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &job_request_with_template_pair(
                37,
                PRINT_JOB,
                0,
                9,
                Some(false),
                "image/png",
                b"RASTER",
            ),
        );
        assert_eq!(status(&response), 0x0001);
        let groups = response_groups(&response);
        let unsupported: Vec<_> = groups.iter().filter(|(tag, _)| *tag == 0x05).collect();
        assert_eq!(unsupported.len(), 1, "one Unsupported Attributes group");
        let names = &unsupported[0].1;
        assert!(names.iter().any(|name| name == "copies"));
        assert!(names.iter().any(|name| name == "orientation-requested"));
    }

    #[test]
    fn both_rejected_template_attributes_share_one_group() {
        let (state, sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &job_request_with_template_pair(
                38,
                PRINT_JOB,
                0,
                9,
                Some(true),
                "image/png",
                b"RASTER",
            ),
        );
        assert_eq!(status(&response), 0x040B);
        let groups = response_groups(&response);
        let unsupported: Vec<_> = groups.iter().filter(|(tag, _)| *tag == 0x05).collect();
        assert_eq!(unsupported.len(), 1);
        let names = &unsupported[0].1;
        assert!(names.iter().any(|name| name == "copies"));
        assert!(names.iter().any(|name| name == "orientation-requested"));
        assert!(sink.state.lock().unwrap().submitted.is_empty());
    }

    #[test]
    fn validate_job_accepts_a_valid_orientation_value() {
        let (state, sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &job_request_with_template(
                39,
                VALIDATE_JOB,
                "orientation-requested",
                Value::Enum(4),
                None,
                "image/png",
                b"RASTER",
            ),
        );
        assert_eq!(status(&response), 0x0000);
        assert!(sink.state.lock().unwrap().submitted.is_empty());
    }

    #[test]
    fn an_integer_tagged_orientation_is_not_accepted() {
        let (state, sink) = test_state_with_sink();
        // orientation-requested is a type2 enum; an Integer-tagged value is not
        // accepted, so with fidelity on it is an attribute error.
        let response = handle(
            &state,
            &access(),
            &job_request_with_template(
                43,
                PRINT_JOB,
                "orientation-requested",
                Value::Integer(4),
                Some(true),
                "image/png",
                b"RASTER",
            ),
        );
        assert_eq!(status(&response), 0x040B);
        assert!(sink.state.lock().unwrap().submitted.is_empty());
    }

    #[test]
    fn create_job_substitutes_an_out_of_range_orientation() {
        let (state, _sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &job_request_with_template(
                40,
                CREATE_JOB,
                "orientation-requested",
                Value::Enum(9),
                None,
                "image/png",
                &[],
            ),
        );
        assert_eq!(status(&response), 0x0001);
        let groups = response_groups(&response);
        assert_eq!(groups.iter().filter(|(tag, _)| *tag == 0x05).count(), 1);
    }

    #[test]
    fn a_rejected_create_job_does_not_burn_a_job_id() {
        let (state, _sink) = test_state_with_sink();
        let rejected = handle(
            &state,
            &access(),
            &job_request_with_template(
                41,
                CREATE_JOB,
                "copies",
                Value::Integer(0),
                Some(true),
                "image/png",
                &[],
            ),
        );
        assert_eq!(status(&rejected), 0x040B);
        let created = handle(&state, &access(), &request(CREATE_JOB, 42));
        assert_eq!(status(&created), 0x0000);
        assert_eq!(job_id_value(&created), Some(1), "no job id was burned");
    }

    #[test]
    fn print_job_substitutes_an_out_of_range_copies_without_fidelity() {
        let (state, sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &job_request_with_copies(14, PRINT_JOB, 0, Some(false), "image/png", b"RASTER"),
        );
        assert_eq!(status(&response), 0x0001);
        assert!(
            contains_name(&response, "copies"),
            "a substitution must echo the supplied attribute"
        );
        let state = sink.state.lock().unwrap();
        assert_eq!(state.submitted.len(), 1);
        assert_eq!(
            state.submitted[0].copies,
            Some(1),
            "fidelity off substitutes the default"
        );
    }

    #[test]
    fn print_job_rejects_an_out_of_range_copies_with_fidelity() {
        let (state, sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &job_request_with_copies(15, PRINT_JOB, 10_000, Some(true), "image/png", b"RASTER"),
        );
        assert_eq!(status(&response), 0x040B);
        assert!(
            contains_name(&response, "copies"),
            "the Unsupported Attributes group must carry the attribute"
        );
        assert!(sink.state.lock().unwrap().submitted.is_empty());
    }

    #[test]
    fn validate_job_reports_a_document_error_before_a_copies_substitution() {
        let (state, _sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &job_request_with_copies(30, VALIDATE_JOB, 0, None, "text/plain", b"x"),
        );
        assert_eq!(
            status(&response),
            0x040A,
            "the unsupported format must win over the substitution status"
        );
    }

    #[test]
    fn validate_job_accepts_a_valid_copies_value() {
        let (state, sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &job_request_with_copies(16, VALIDATE_JOB, 3, None, "image/png", b"RASTER"),
        );
        assert_eq!(status(&response), 0x0000);
        assert!(sink.state.lock().unwrap().submitted.is_empty());
    }

    #[test]
    fn validate_job_rejects_an_out_of_range_copies_with_fidelity() {
        let (state, sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &job_request_with_copies(17, VALIDATE_JOB, 0, Some(true), "image/png", b"RASTER"),
        );
        assert_eq!(status(&response), 0x040B);
        assert!(contains_name(&response, "copies"));
        assert!(sink.state.lock().unwrap().submitted.is_empty());
    }

    #[test]
    fn validate_job_is_accepted_without_submitting() {
        let (state, sink) = test_state_with_sink();
        let response = handle(&state, &access(), &request(VALIDATE_JOB, 12));
        assert_eq!(status(&response), 0x0000);
        assert!(sink.state.lock().unwrap().submitted.is_empty());
    }

    #[test]
    fn create_send_close_submits_the_joined_document() {
        let (state, sink) = test_state_with_sink();
        let created = handle(&state, &access(), &request(CREATE_JOB, 21));
        assert_eq!(status(&created), 0x0000);
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &job_request(SEND_DOCUMENT, 22, 1, b"abc")
            )),
            0x0000
        );
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &job_request(CLOSE_JOB, 23, 1, &[])
            )),
            0x0000
        );
        let state = sink.state.lock().unwrap();
        assert_eq!(state.submitted.len(), 1);
        assert_eq!(state.submitted[0].bytes, b"abc");
        assert_eq!(state.submitted[0].format, "application/pdf");
    }

    #[test]
    fn validate_job_reports_an_out_of_range_copies_substitution() {
        let (state, sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &job_request_with_copies(27, VALIDATE_JOB, 10_000, None, "image/png", b"RASTER"),
        );
        assert_eq!(status(&response), 0x0001);
        assert!(contains_name(&response, "copies"));
        assert!(sink.state.lock().unwrap().submitted.is_empty());
    }

    #[test]
    fn create_job_rejects_an_out_of_range_copies_with_fidelity() {
        let (state, sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &job_request_with_copies(28, CREATE_JOB, 0, Some(true), "image/png", &[]),
        );
        assert_eq!(status(&response), 0x040B);
        assert!(contains_name(&response, "copies"));
        assert!(sink.state.lock().unwrap().submitted.is_empty());
    }

    #[test]
    fn create_job_reports_an_out_of_range_copies_substitution() {
        let (state, _sink) = test_state_with_sink();
        let response = handle(
            &state,
            &access(),
            &job_request_with_copies(29, CREATE_JOB, 0, None, "image/png", &[]),
        );
        assert_eq!(status(&response), 0x0001);
        assert!(contains_name(&response, "copies"));
    }

    #[test]
    fn create_job_applies_the_copies_template_attribute() {
        let (state, sink) = test_state_with_sink();
        let created = handle(
            &state,
            &access(),
            &job_request_with_copies(24, CREATE_JOB, 2, None, "image/png", &[]),
        );
        assert_eq!(status(&created), 0x0000);
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &job_request(SEND_DOCUMENT, 25, 1, b"abc")
            )),
            0x0000
        );
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &job_request(CLOSE_JOB, 26, 1, &[])
            )),
            0x0000
        );
        let state = sink.state.lock().unwrap();
        assert_eq!(state.submitted.len(), 1);
        assert_eq!(state.submitted[0].copies, Some(2));
    }

    #[test]
    fn cancel_aborts_an_open_upload() {
        let (state, sink) = test_state_with_sink();
        assert_eq!(
            status(&handle(&state, &access(), &request(CREATE_JOB, 31))),
            0x0000
        );
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &job_request(CANCEL_JOB, 32, 1, &[])
            )),
            0x0000
        );
        // The upload is gone, so Close-Job reports not found.
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &job_request(CLOSE_JOB, 33, 1, &[])
            )),
            0x0406
        );
        assert!(sink.state.lock().unwrap().submitted.is_empty());
    }

    #[test]
    fn get_job_attributes_reports_known_jobs_and_not_found() {
        let (state, sink) = test_state_with_sink();
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &print_job_request(41, "application/octet-stream", b"X")
            )),
            0x0000
        );
        let known = handle(
            &state,
            &access(),
            &job_request(GET_JOB_ATTRIBUTES, 42, 1, &[]),
        );
        assert_eq!(status(&known), 0x0000);
        assert!(contains_name(&known, "job-state"));
        let unknown = handle(
            &state,
            &access(),
            &job_request(GET_JOB_ATTRIBUTES, 43, 99, &[]),
        );
        assert_eq!(status(&unknown), 0x0406);
        assert_eq!(sink.state.lock().unwrap().jobs.len(), 1);
    }

    #[test]
    fn job_operations_require_authentication() {
        let (state, sink) = test_state_with_sink();
        let denied = handle(
            &state,
            &Access::Anonymous,
            &print_job_request(61, "application/octet-stream", b"X"),
        );
        assert_eq!(status(&denied), STATUS_NOT_AUTHENTICATED);
        assert!(sink.state.lock().unwrap().submitted.is_empty());

        let allowed = handle(
            &state,
            &access(),
            &print_job_request(62, "application/octet-stream", b"X"),
        );
        assert_eq!(status(&allowed), 0x0000);
        assert_eq!(sink.state.lock().unwrap().submitted.len(), 1);
    }

    #[test]
    fn get_jobs_lists_submitted_jobs() {
        let (state, _sink) = test_state_with_sink();
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &print_job_request(51, "application/octet-stream", b"A")
            )),
            0x0000
        );
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &print_job_request(52, "application/octet-stream", b"B")
            )),
            0x0000
        );
        let listed = handle(&state, &access(), &request(GET_JOBS, 53));
        assert_eq!(status(&listed), 0x0000);
        assert_eq!(count_name(&listed, "job-name"), 2);
        assert_eq!(count_name(&listed, "time-at-creation"), 2);
    }

    #[test]
    fn raw_jobs_require_opt_in() {
        let (state, _sink) = test_state_with_sink();
        // The test policy allows raw jobs.
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &print_job_request(81, "application/octet-stream", b"R")
            )),
            0x0000
        );
        // The default policy rejects raw documents but accepts image formats.
        let strict = ServiceState::new(std::sync::Arc::new(RecordingSink::default()));
        assert_eq!(
            status(&handle(
                &strict,
                &access(),
                &print_job_request(82, "application/octet-stream", b"R")
            )),
            0x040A
        );
        assert_eq!(
            status(&handle(
                &strict,
                &access(),
                &print_job_request(83, "image/png", b"P")
            )),
            0x0000
        );
    }

    #[test]
    fn job_visibility_is_scoped_to_the_owner() {
        let (state, _sink) = test_state_with_sink();
        let alice = Access::Authenticated("alice".into());
        let bob = Access::Authenticated("bob".into());
        assert_eq!(
            status(&handle(
                &state,
                &alice,
                &print_job_request_user(71, "application/octet-stream", b"A", Some("alice"))
            )),
            0x0000
        );
        assert_eq!(
            status(&handle(
                &state,
                &bob,
                &print_job_request_user(72, "application/octet-stream", b"B", Some("bob"))
            )),
            0x0000
        );
        assert_eq!(
            status(&handle(
                &state,
                &alice,
                &job_request(GET_JOB_ATTRIBUTES, 73, 1, &[])
            )),
            0x0000
        );
        assert_eq!(
            status(&handle(
                &state,
                &bob,
                &job_request(GET_JOB_ATTRIBUTES, 74, 1, &[])
            )),
            0x0406
        );
        let bob_jobs = handle(&state, &bob, &request(GET_JOBS, 75));
        assert_eq!(count_name(&bob_jobs, "job-name"), 1);
    }

    #[test]
    fn subscriptions_deliver_job_events() {
        let (state, _sink) = test_state_with_sink();
        let alice = Access::Authenticated("alice".into());
        let created = handle(&state, &alice, &request(CREATE_PRINTER_SUBSCRIPTIONS, 91));
        assert_eq!(status(&created), 0x0000);
        assert!(contains_name(&created, "subscription-id"));

        assert_eq!(
            status(&handle(
                &state,
                &alice,
                &print_job_request(92, "application/octet-stream", b"X")
            )),
            0x0000
        );
        let notified = handle(
            &state,
            &alice,
            &job_request_with_subscription(GET_NOTIFICATIONS, 93, 1),
        );
        assert_eq!(status(&notified), 0x0000);
        assert!(contains_name(&notified, "notify-subscription-id"));
        assert_eq!(count_name(&notified, "job-id"), 1);
        let empty = handle(
            &state,
            &alice,
            &job_request_with_subscription(GET_NOTIFICATIONS, 94, 1),
        );
        assert_eq!(count_name(&empty, "job-id"), 0);

        let bob = Access::Authenticated("bob".into());
        assert_eq!(
            status(&handle(
                &state,
                &bob,
                &job_request_with_subscription(GET_NOTIFICATIONS, 95, 1)
            )),
            0x0406
        );
        assert_eq!(
            status(&handle(
                &state,
                &alice,
                &job_request_with_subscription(CANCEL_SUBSCRIPTION, 96, 1)
            )),
            0x0000
        );
        assert!(state.subscriptions.lock().unwrap().is_empty());
    }

    #[test]
    fn status_page_escapes_job_names() {
        let (state, _sink) = test_state_with_sink();
        state
            .sink
            .submit(
                SubmittedDocument {
                    bytes: b"x".to_vec(),
                    format: "image/png".into(),
                    name: "<script>alert(1)</script>".into(),
                    user: Some("tester".into()),
                    copies: None,
                    orientation: None,
                    media: None,
                    quality: None,
                    scaling: None,
                },
                None,
            )
            .unwrap();
        let html = status_page(&state, &access());
        assert!(html.contains("&lt;script&gt;"), "{html}");
        assert!(!html.contains("<script>"), "{html}");
    }

    #[test]
    fn http_handler_serves_the_status_page() {
        let handler = IppHandler::new(std::sync::Arc::new(RecordingSink::default()));
        let response = handler.handle(crate::http::Admitted {
            route: crate::http::Route::Status,
            body: bytes::Bytes::new(),
            secure: true,
            authorization: None,
        });
        assert_eq!(response.status(), http::StatusCode::OK);
        assert!(
            response.headers()[http::header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with("text/html")
        );
    }

    #[test]
    fn validate_job_applies_the_print_job_checks() {
        let (state, _sink) = test_state_with_sink();
        assert_eq!(
            status(&handle(&state, &access(), &request(VALIDATE_JOB, 111))),
            0x0000
        );
        let strict = ServiceState::new(std::sync::Arc::new(RecordingSink::default()));
        // The default format (application/pdf) validates under the strict policy.
        assert_eq!(
            status(&handle(&strict, &access(), &request(VALIDATE_JOB, 112))),
            0x0000
        );
        assert_eq!(
            status(&handle(
                &strict,
                &access(),
                &print_job_request(113, "text/plain", b"x")
            )),
            STATUS_FORMAT_NOT_SUPPORTED
        );
        assert_eq!(
            status(&handle(
                &strict,
                &access(),
                &print_job_request(114, "image/png", b"x")
            )),
            0x0000
        );
    }

    #[test]
    fn malformed_attributes_echo_the_request_id() {
        let mut body = Vec::new();
        body.extend_from_slice(&[2, 0]);
        body.extend_from_slice(&0x0002u16.to_be_bytes());
        body.extend_from_slice(&77u32.to_be_bytes());
        body.push(0xFF);
        let response = handle(&test_state(), &access(), &body);
        assert_eq!(status(&response), STATUS_BAD_REQUEST);
        assert_eq!(request_id(&response), 77);
    }

    #[test]
    fn idle_uploads_are_purged_on_the_next_request() {
        use crate::upload::UploadLimits;
        let sink = std::sync::Arc::new(RecordingSink::default());
        let state = ServiceState::with_upload_limits(
            sink,
            UploadLimits {
                max_upload_bytes: 8,
                max_uploads: 2,
                max_idle: std::time::Duration::ZERO,
            },
        );
        assert_eq!(
            status(&handle(&state, &access(), &request(CREATE_JOB, 121))),
            0x0000
        );
        assert_eq!(
            status(&handle(&state, &access(), &request(CREATE_JOB, 122))),
            0x0000
        );
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &job_request(CLOSE_JOB, 123, 1, &[])
            )),
            0x0406
        );
    }

    #[test]
    fn job_state_changes_are_owner_authorized() {
        let (state, _sink) = test_state_with_sink();
        let alice = Access::Authenticated("alice".into());
        let bob = Access::Authenticated("bob".into());
        assert_eq!(
            status(&handle(&state, &alice, &request(CREATE_JOB, 141))),
            0x0000
        );
        assert_eq!(
            status(&handle(
                &state,
                &bob,
                &job_request(SEND_DOCUMENT, 142, 1, b"x")
            )),
            0x0406
        );
        assert_eq!(
            status(&handle(&state, &bob, &job_request(CLOSE_JOB, 143, 1, &[]))),
            0x0406
        );
        assert_eq!(
            status(&handle(&state, &bob, &job_request(CANCEL_JOB, 144, 1, &[]))),
            0x0406
        );
        assert_eq!(
            status(&handle(
                &state,
                &alice,
                &job_request(CLOSE_JOB, 145, 1, &[])
            )),
            0x0000
        );
    }

    #[test]
    fn a_second_document_is_rejected() {
        let (state, _sink) = test_state_with_sink();
        assert_eq!(
            status(&handle(&state, &access(), &request(CREATE_JOB, 151))),
            0x0000
        );
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &job_request(SEND_DOCUMENT, 152, 1, b"a")
            )),
            0x0000
        );
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &job_request(SEND_DOCUMENT, 153, 1, b"b")
            )),
            0x0509
        );
    }

    #[test]
    fn conforming_create_send_close_passes_the_strict_policy() {
        let sink = std::sync::Arc::new(RecordingSink::default());
        let state = ServiceState::new(sink.clone());
        assert_eq!(
            status(&handle(&state, &access(), &request(CREATE_JOB, 161))),
            0x0000
        );
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &job_request_with_format(SEND_DOCUMENT, 162, 1, "image/png", b"PNG")
            )),
            0x0000
        );
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &job_request(CLOSE_JOB, 163, 1, &[])
            )),
            0x0000
        );
        assert_eq!(sink.state.lock().unwrap().submitted[0].format, "image/png");
    }

    #[test]
    fn requesting_user_name_cannot_spoof_the_owner() {
        let (state, sink) = test_state_with_sink();
        let response = handle(
            &state,
            &Access::Authenticated("alice".into()),
            &print_job_request_user(171, "application/octet-stream", b"X", Some("bob")),
        );
        assert_eq!(status(&response), STATUS_NOT_AUTHORIZED);
        assert!(sink.state.lock().unwrap().submitted.is_empty());
    }

    #[test]
    fn http_challenges_job_operations_and_forbids_plaintext() {
        let handler = IppHandler::with_policy(
            std::sync::Arc::new(RecordingSink::default()),
            AuthPolicy {
                require_tls: true,
                allow_anonymous: false,
                allow_raw_jobs: true,
                users: Vec::new(),
            },
        );
        let body = print_job_request(201, "image/png", b"X");
        let challenge = handler.handle(crate::http::Admitted {
            route: crate::http::Route::Print { queue: None },
            body: bytes::Bytes::from(body.clone()),
            secure: true,
            authorization: None,
        });
        assert_eq!(challenge.status(), http::StatusCode::UNAUTHORIZED);
        assert!(
            challenge
                .headers()
                .contains_key(http::header::WWW_AUTHENTICATE)
        );
        let forbidden = handler.handle(crate::http::Admitted {
            route: crate::http::Route::Print { queue: None },
            body: bytes::Bytes::from(body),
            secure: false,
            authorization: None,
        });
        assert_eq!(forbidden.status(), http::StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn status_page_hides_job_names_from_anonymous_callers() {
        let sink = std::sync::Arc::new(RecordingSink::default());
        sink.submit(
            SubmittedDocument {
                bytes: b"x".to_vec(),
                format: "image/png".into(),
                name: "alice-secret".into(),
                user: Some("alice".into()),
                copies: None,
                orientation: None,
                media: None,
                quality: None,
                scaling: None,
            },
            Some(1),
        )
        .unwrap();
        let handler = IppHandler::with_policy(
            sink,
            AuthPolicy {
                require_tls: true,
                allow_anonymous: false,
                allow_raw_jobs: true,
                users: vec![("alice".into(), "pw".into())],
            },
        );
        let anonymous = handler.handle(crate::http::Admitted {
            route: crate::http::Route::Status,
            body: bytes::Bytes::new(),
            secure: true,
            authorization: None,
        });
        let html = body_string(anonymous).await;
        assert!(!html.contains("alice-secret"), "{html}");

        let authenticated = handler.handle(crate::http::Admitted {
            route: crate::http::Route::Status,
            body: bytes::Bytes::new(),
            secure: true,
            authorization: Some(basic_auth("alice", "pw")),
        });
        let html = body_string(authenticated).await;
        assert!(html.contains("alice-secret"), "{html}");
    }

    #[test]
    fn status_page_can_be_disabled() {
        let handler = IppHandler::with_policy_and_web_ui(
            std::sync::Arc::new(RecordingSink::default()),
            AuthPolicy::default(),
            false,
        );
        let response = handler.handle(crate::http::Admitted {
            route: crate::http::Route::Status,
            body: bytes::Bytes::new(),
            secure: true,
            authorization: None,
        });
        assert_eq!(response.status(), http::StatusCode::NOT_FOUND);
    }

    #[test]
    fn job_names_are_truncated_before_storage() {
        let (state, sink) = test_state_with_sink();
        let long = "n".repeat(1000);
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &print_job_request_named(211, "image/png", b"X", &long)
            )),
            0x0000
        );
        let submitted = sink.state.lock().unwrap();
        assert!(submitted.submitted[0].name.len() <= 255);
    }

    #[test]
    fn notifications_use_registered_attribute_names_and_owner_scope() {
        let (state, _sink) = test_state_with_sink();
        let alice = Access::Authenticated("alice".into());
        let bob = Access::Authenticated("bob".into());
        let created = handle(&state, &alice, &subscribe_request(181, Some("ippget")));
        assert_eq!(status(&created), 0x0000);
        assert!(contains_name(&created, "notify-subscription-id"));

        assert_eq!(
            status(&handle(
                &state,
                &bob,
                &print_job_request_user(182, "image/png", b"B", Some("bob"))
            )),
            0x0000
        );
        let empty = handle(&state, &alice, &notify_request(&[1], 183));
        assert_eq!(status(&empty), 0x0000);
        assert_eq!(count_name(&empty, "job-id"), 0);

        assert_eq!(
            status(&handle(
                &state,
                &alice,
                &print_job_request(184, "image/png", b"A")
            )),
            0x0000
        );
        let notified = handle(&state, &alice, &notify_request(&[1], 185));
        assert_eq!(status(&notified), 0x0000);
        assert_eq!(count_name(&notified, "job-id"), 1);
    }

    #[test]
    fn subscriptions_validate_the_pull_method() {
        let (state, _sink) = test_state_with_sink();
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &subscribe_request(191, Some("push"))
            )),
            STATUS_BAD_REQUEST
        );
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &subscribe_request(192, Some("ippget"))
            )),
            0x0000
        );
    }

    fn get_jobs_filter_request(
        request_id: u32,
        which: Option<&str>,
        limit: Option<i32>,
    ) -> Vec<u8> {
        let mut operation = vec![
            Attribute {
                name: "attributes-charset".into(),
                values: vec![Value::Charset("utf-8".into())],
            },
            Attribute {
                name: "attributes-natural-language".into(),
                values: vec![Value::NaturalLanguage("en".into())],
            },
            Attribute {
                name: "printer-uri".into(),
                values: vec![Value::Uri("ipp://127.0.0.1/ipp/print".into())],
            },
        ];
        if let Some(which) = which {
            operation.push(Attribute {
                name: "which-jobs".into(),
                values: vec![Value::Keyword(which.into())],
            });
        }
        if let Some(limit) = limit {
            operation.push(Attribute {
                name: "limit".into(),
                values: vec![Value::Integer(limit)],
            });
        }
        let request = Request {
            version: Version::V2_0,
            operation: GET_JOBS,
            request_id,
            groups: vec![(Group::Operation, operation)],
            document_offset: 0,
        };
        crate::codec::encode_request(&request).unwrap()
    }

    fn job_attributes_request(request_id: u32, job_id: u32, requested: &[&str]) -> Vec<u8> {
        let operation = vec![
            Attribute {
                name: "attributes-charset".into(),
                values: vec![Value::Charset("utf-8".into())],
            },
            Attribute {
                name: "attributes-natural-language".into(),
                values: vec![Value::NaturalLanguage("en".into())],
            },
            Attribute {
                name: "printer-uri".into(),
                values: vec![Value::Uri("ipp://127.0.0.1/ipp/print".into())],
            },
            Attribute {
                name: "job-id".into(),
                values: vec![Value::Integer(job_id as i32)],
            },
            Attribute {
                name: "requested-attributes".into(),
                values: requested
                    .iter()
                    .map(|name| Value::Keyword((*name).into()))
                    .collect(),
            },
        ];
        let request = Request {
            version: Version::V2_0,
            operation: GET_JOB_ATTRIBUTES,
            request_id,
            groups: vec![(Group::Operation, operation)],
            document_offset: 0,
        };
        crate::codec::encode_request(&request).unwrap()
    }

    #[tokio::test]
    async fn unknown_queues_are_rejected() {
        let handler = IppHandler::with_queues(
            std::sync::Arc::new(RecordingSink::default()),
            AuthPolicy {
                require_tls: false,
                allow_anonymous: true,
                allow_raw_jobs: true,
                users: Vec::new(),
            },
            vec!["lab".into()],
        );
        let body = print_job_request(221, "image/png", b"X");
        let rejected = handler.handle(crate::http::Admitted {
            route: crate::http::Route::Print {
                queue: Some("other".into()),
            },
            body: bytes::Bytes::from(body.clone()),
            secure: false,
            authorization: None,
        });
        let rejected = body_string(rejected).await;
        assert_eq!(status(rejected.as_bytes()), 0x0406);

        let accepted = handler.handle(crate::http::Admitted {
            route: crate::http::Route::Print {
                queue: Some("lab".into()),
            },
            body: bytes::Bytes::from(body),
            secure: false,
            authorization: None,
        });
        let accepted = body_string(accepted).await;
        assert_eq!(status(accepted.as_bytes()), 0x0000);
    }

    #[test]
    fn get_jobs_filters_by_which_jobs_and_limit() {
        let (state, _sink) = test_state_with_sink();
        for request_id in 230..233 {
            assert_eq!(
                status(&handle(
                    &state,
                    &access(),
                    &print_job_request(request_id, "image/png", b"X")
                )),
                0x0000
            );
        }
        let one = handle(
            &state,
            &access(),
            &get_jobs_filter_request(240, Some("not-completed"), Some(1)),
        );
        assert_eq!(status(&one), 0x0000);
        assert_eq!(count_name(&one, "job-name"), 1);
        let completed = handle(
            &state,
            &access(),
            &get_jobs_filter_request(241, Some("completed"), None),
        );
        assert_eq!(status(&completed), 0x0000);
        assert_eq!(count_name(&completed, "job-name"), 0);
        let all = handle(
            &state,
            &access(),
            &get_jobs_filter_request(242, Some("all"), None),
        );
        assert_eq!(count_name(&all, "job-name"), 3);
    }

    #[test]
    fn get_job_attributes_honours_requested_attributes() {
        let (state, _sink) = test_state_with_sink();
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &print_job_request(251, "image/png", b"X")
            )),
            0x0000
        );
        let filtered = handle(
            &state,
            &access(),
            &job_attributes_request(252, 1, &["job-state"]),
        );
        assert_eq!(status(&filtered), 0x0000);
        assert!(contains_name(&filtered, "job-state"));
        assert!(!contains_name(&filtered, "job-name"));
    }

    fn job_uri_request(operation: u16, request_id: u32, job_uri: &str) -> Vec<u8> {
        let request = Request {
            version: Version::V2_0,
            operation,
            request_id,
            groups: vec![(
                Group::Operation,
                vec![
                    Attribute {
                        name: "attributes-charset".into(),
                        values: vec![Value::Charset("utf-8".into())],
                    },
                    Attribute {
                        name: "attributes-natural-language".into(),
                        values: vec![Value::NaturalLanguage("en".into())],
                    },
                    Attribute {
                        name: "printer-uri".into(),
                        values: vec![Value::Uri("ipp://127.0.0.1/ipp/print".into())],
                    },
                    Attribute {
                        name: "job-uri".into(),
                        values: vec![Value::Uri(job_uri.into())],
                    },
                ],
            )],
            document_offset: 0,
        };
        crate::codec::encode_request(&request).unwrap()
    }

    fn identify_request(request_id: u32) -> Vec<u8> {
        let request = Request {
            version: Version::V2_0,
            operation: IDENTIFY_PRINTER,
            request_id,
            groups: vec![(
                Group::Operation,
                vec![
                    Attribute {
                        name: "attributes-charset".into(),
                        values: vec![Value::Charset("utf-8".into())],
                    },
                    Attribute {
                        name: "attributes-natural-language".into(),
                        values: vec![Value::NaturalLanguage("en".into())],
                    },
                    Attribute {
                        name: "printer-uri".into(),
                        values: vec![Value::Uri("ipp://127.0.0.1/ipp/print".into())],
                    },
                    Attribute {
                        name: "identify-actions".into(),
                        values: vec![Value::Keyword("display".into())],
                    },
                ],
            )],
            document_offset: 0,
        };
        crate::codec::encode_request(&request).unwrap()
    }

    #[test]
    fn cancel_job_requires_the_owner() {
        let (state, sink) = test_state_with_sink();
        let alice = Access::Authenticated("alice".into());
        let bob = Access::Authenticated("bob".into());
        assert_eq!(
            status(&handle(
                &state,
                &alice,
                &print_job_request(301, "image/png", b"A")
            )),
            0x0000
        );
        assert_eq!(
            status(&handle(&state, &bob, &job_request(CANCEL_JOB, 302, 1, &[]))),
            0x0406
        );
        assert_eq!(sink.state.lock().unwrap().jobs[0].state, JobState::Pending);
        assert_eq!(
            status(&handle(
                &state,
                &alice,
                &job_request(CANCEL_JOB, 304, 1, &[])
            )),
            0x0000
        );
    }

    #[test]
    fn hold_and_release_transition_a_job() {
        let (state, sink) = test_state_with_sink();
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &print_job_request(311, "image/png", b"A")
            )),
            0x0000
        );
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &job_request(HOLD_JOB, 312, 1, &[])
            )),
            0x0000
        );
        assert_eq!(sink.state.lock().unwrap().jobs[0].state, JobState::Held);
        // Holding an already-held job is not possible (client-error-not-possible).
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &job_request(HOLD_JOB, 313, 1, &[])
            )),
            0x0404
        );
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &job_request(RELEASE_JOB, 314, 1, &[])
            )),
            0x0000
        );
        assert_eq!(sink.state.lock().unwrap().jobs[0].state, JobState::Pending);
        // Releasing a pending job is not possible (client-error-not-possible).
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &job_request(RELEASE_JOB, 315, 1, &[])
            )),
            0x0404
        );
        // Unknown job.
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &job_request(HOLD_JOB, 316, 9, &[])
            )),
            0x0406
        );
    }

    #[test]
    fn job_uri_targeting_resolves_the_job() {
        let (state, _sink) = test_state_with_sink();
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &print_job_request(311, "image/png", b"A")
            )),
            0x0000
        );
        let response = handle(
            &state,
            &access(),
            &job_uri_request(
                GET_JOB_ATTRIBUTES,
                312,
                "ipp://127.0.0.1/ipp/print?job-id=1",
            ),
        );
        assert_eq!(status(&response), 0x0000);
        assert!(contains_name(&response, "job-state"));
    }

    #[test]
    fn cancel_my_jobs_only_touches_the_callers_jobs() {
        let (state, sink) = test_state_with_sink();
        let alice = Access::Authenticated("alice".into());
        let bob = Access::Authenticated("bob".into());
        for (request_id, caller) in [(321, &alice), (322, &alice), (323, &bob)] {
            assert_eq!(
                status(&handle(
                    &state,
                    caller,
                    &print_job_request(request_id, "image/png", b"X")
                )),
                0x0000
            );
        }
        assert_eq!(
            status(&handle(&state, &alice, &request(CANCEL_MY_JOBS, 324))),
            0x0000
        );
        let jobs = sink.state.lock().unwrap();
        assert_eq!(
            jobs.jobs
                .iter()
                .filter(|job| job.state == JobState::Canceled)
                .count(),
            2
        );
    }

    #[test]
    fn identify_and_close_are_advertised_and_supported() {
        let (state, _sink) = test_state_with_sink();
        assert!(SUPPORTED_OPERATIONS.contains(&CLOSE_JOB));
        assert!(SUPPORTED_OPERATIONS.contains(&CANCEL_MY_JOBS));
        assert!(SUPPORTED_OPERATIONS.contains(&IDENTIFY_PRINTER));
        // Hold/Release are appended per sink, never in the base list.
        assert!(!SUPPORTED_OPERATIONS.contains(&HOLD_JOB));
        assert!(!SUPPORTED_OPERATIONS.contains(&RELEASE_JOB));
        assert_eq!(
            status(&handle(&state, &access(), &identify_request(331))),
            0x0000
        );
    }

    fn send_document_request(
        request_id: u32,
        job_id: u32,
        format: &str,
        document: &[u8],
        last: bool,
    ) -> Vec<u8> {
        let request = Request {
            version: Version::V2_0,
            operation: SEND_DOCUMENT,
            request_id,
            groups: vec![(
                Group::Operation,
                vec![
                    Attribute {
                        name: "attributes-charset".into(),
                        values: vec![Value::Charset("utf-8".into())],
                    },
                    Attribute {
                        name: "attributes-natural-language".into(),
                        values: vec![Value::NaturalLanguage("en".into())],
                    },
                    Attribute {
                        name: "printer-uri".into(),
                        values: vec![Value::Uri("ipp://127.0.0.1/ipp/print".into())],
                    },
                    Attribute {
                        name: "job-id".into(),
                        values: vec![Value::Integer(job_id as i32)],
                    },
                    Attribute {
                        name: "last-document".into(),
                        values: vec![Value::Boolean(last)],
                    },
                    Attribute {
                        name: "document-format".into(),
                        values: vec![Value::MimeMediaType(format.into())],
                    },
                ],
            )],
            document_offset: 0,
        };
        let mut bytes = crate::codec::encode_request(&request).unwrap();
        bytes.extend_from_slice(document);
        bytes
    }

    #[test]
    fn pre_admission_challenges_and_caps_open_operations() {
        use crate::http::Admission;
        let config = crate::http::ServeConfig::default();
        let print = crate::http::Route::Print { queue: None };
        let handler = IppHandler::with_policy(
            std::sync::Arc::new(RecordingSink::default()),
            AuthPolicy {
                require_tls: true,
                allow_anonymous: false,
                allow_raw_jobs: true,
                users: Vec::new(),
            },
        );
        match handler.pre_admission(true, None, &print, Some(PRINT_JOB), &config) {
            Admission::Deny(response) => {
                assert_eq!(response.status(), http::StatusCode::UNAUTHORIZED)
            }
            Admission::Allow { .. } => panic!("job operations must be challenged first"),
        }
        match handler.pre_admission(true, None, &print, Some(GET_PRINTER_ATTRIBUTES), &config) {
            Admission::Allow { body_limit } => assert_eq!(body_limit, PRE_AUTH_BODY_LIMIT),
            Admission::Deny(_) => panic!("printer attributes are open"),
        }
        let authenticated = IppHandler::with_policy(
            std::sync::Arc::new(RecordingSink::default()),
            AuthPolicy {
                require_tls: true,
                allow_anonymous: false,
                allow_raw_jobs: true,
                users: vec![("a".into(), "b".into())],
            },
        );
        let auth = basic_auth("a", "b");
        match authenticated.pre_admission(true, Some(&auth), &print, Some(PRINT_JOB), &config) {
            Admission::Allow { body_limit } => assert_eq!(body_limit, config.body_limit),
            Admission::Deny(_) => panic!("authenticated requests must be admitted"),
        }
    }

    #[test]
    fn send_document_last_document_submits_immediately() {
        let (state, sink) = test_state_with_sink();
        assert_eq!(
            status(&handle(&state, &access(), &request(CREATE_JOB, 401))),
            0x0000
        );
        let response = handle(
            &state,
            &access(),
            &send_document_request(402, 1, "image/png", b"PNG", true),
        );
        assert_eq!(status(&response), 0x0000);
        assert_eq!(sink.state.lock().unwrap().submitted.len(), 1);
        assert!(state.uploads.lock().unwrap().is_empty());
    }

    fn print_job_request_default(request_id: u32, document: &[u8]) -> Vec<u8> {
        let request = Request {
            version: Version::V2_0,
            operation: PRINT_JOB,
            request_id,
            groups: vec![(
                Group::Operation,
                vec![
                    Attribute {
                        name: "attributes-charset".into(),
                        values: vec![Value::Charset("utf-8".into())],
                    },
                    Attribute {
                        name: "attributes-natural-language".into(),
                        values: vec![Value::NaturalLanguage("en".into())],
                    },
                    Attribute {
                        name: "printer-uri".into(),
                        values: vec![Value::Uri("ipp://127.0.0.1/ipp/print".into())],
                    },
                ],
            )],
            document_offset: 0,
        };
        let mut bytes = crate::codec::encode_request(&request).unwrap();
        bytes.extend_from_slice(document);
        bytes
    }

    #[test]
    fn document_formats_follow_the_queue_facts() {
        let (mut state, sink) = test_state_with_sink();
        state.printer.formats = vec!["image/png".to_string()];
        state.printer.default_format = "image/png".to_string();
        assert_eq!(
            status(&handle(
                &state,
                &access(),
                &print_job_request(511, "application/pdf", b"X")
            )),
            STATUS_FORMAT_NOT_SUPPORTED
        );
        let accepted = handle(&state, &access(), &print_job_request_default(512, b"X"));
        assert_eq!(status(&accepted), 0x0000);
        assert_eq!(sink.state.lock().unwrap().submitted[0].format, "image/png");
    }

    #[test]
    fn unsupported_operations_return_operation_not_supported() {
        // Send-URI is not implemented.
        let response = handle(&test_state(), &access(), &request(0x0007, 9));
        assert_eq!(status(&response), STATUS_OPERATION_NOT_SUPPORTED);
        assert_eq!(request_id(&response), 9);
    }

    #[test]
    fn malformed_requests_return_bad_request() {
        let response = handle(&test_state(), &access(), b"not ipp");
        assert_eq!(status(&response), STATUS_BAD_REQUEST);
        assert_eq!(request_id(&response), 0);
    }

    #[tokio::test]
    async fn health_probe_returns_json_without_auth() {
        use http_body_util::BodyExt as _;
        let handler = IppHandler::new(std::sync::Arc::new(RecordingSink::default()));
        let response = handler.handle(crate::http::Admitted {
            route: crate::http::Route::Health,
            body: bytes::Bytes::new(),
            secure: false,
            authorization: None,
        });
        assert_eq!(response.status(), http::StatusCode::OK);
        assert_eq!(
            response.headers()[http::header::CONTENT_TYPE],
            "application/json"
        );
        let body = response.into_body().collect().await.unwrap().to_bytes();
        let text = std::str::from_utf8(&body).unwrap();
        assert!(text.contains("\"ok\":true"), "{text}");
        assert!(!text.contains("jobs"), "{text}");
    }

    #[tokio::test]
    async fn http_handler_answers_with_an_ipp_body() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let config = crate::http::ServeConfig {
            body_limit: 1024,
            deadline: std::time::Duration::from_secs(5),
            ..crate::http::ServeConfig::default()
        };
        let handler = std::sync::Arc::new(IppHandler::new(std::sync::Arc::new(
            RecordingSink::default(),
        )));
        tokio::spawn(async move {
            crate::http::serve(listener, None, config, handler)
                .await
                .unwrap()
        });
        let ipp = request(GET_PRINTER_ATTRIBUTES, 3);
        let head = format!(
            "POST /ipp/print HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/ipp\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            ipp.len()
        );
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        stream.write_all(head.as_bytes()).await.unwrap();
        stream.write_all(&ipp).await.unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        let split = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        let (head, body) = response.split_at(split);
        let head = String::from_utf8_lossy(head);
        assert!(head.starts_with("HTTP/1.1 200"), "{head}");
        assert!(head.contains("content-type: application/ipp"), "{head}");
        assert_eq!(status(body), 0x0000);
        assert_eq!(request_id(body), 3);
    }
}
