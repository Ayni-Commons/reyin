//! IPP job submission seam: operation-attribute helpers and the sink trait.
#![forbid(unsafe_code)]

use crate::codec::{Attribute, Group, Request, Response, Value};

/// The print scaling an IPP submission requests (PWG 5100.13 §6.2.5, formerly
/// PWG 5100.16 §6.2.2).
///
/// `auto` and `auto-fit` both map to the core's downscale-only fit: the PWG
/// distinction (auto may fill on zero-margin media) is not implemented yet.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PrintScaling {
    /// `auto` / `auto-fit`: fit when the document is larger than the label,
    /// never enlarging a smaller page.
    Auto,
    /// `fit`: scale to fit inside the label, keeping proportions.
    Fit,
    /// `fill`: scale to fill the label, cropping.
    Fill,
    /// `none`: print at the document's own size.
    None,
}

/// A complete document ready for atomic submission to the core.
#[derive(Debug)]
pub struct SubmittedDocument {
    /// Document bytes (after the IPP attribute section).
    pub bytes: Vec<u8>,
    /// Requested document format keyword.
    pub format: String,
    /// Job name (may be empty).
    pub name: String,
    /// Authenticated requester, when provided.
    pub user: Option<String>,
    /// Requested copies (the applied job-template attribute), when present.
    pub copies: Option<u32>,
    /// Requested orientation (IPP 3..=6), when present.
    pub orientation: Option<u32>,
    /// Requested media stock, when present.
    pub media: Option<MediaStock>,
    /// Requested print quality (3 draft, 4 normal, 5 high), when present.
    pub quality: Option<u32>,
    /// Requested print scaling, when present.
    pub scaling: Option<PrintScaling>,
}

/// The state of a submitted job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobState {
    /// Pending.
    Pending = 3,
    /// Held.
    Held = 4,
    /// Processing.
    Processing = 5,
    /// Completed.
    Completed = 9,
    /// Canceled.
    Canceled = 7,
    /// Aborted.
    Aborted = 8,
}
impl JobState {
    /// The IPP enum value.
    pub fn value(self) -> i32 {
        self as i32
    }
}

/// A job snapshot returned by the sink.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobInfo {
    /// Assigned job id.
    pub job_id: u32,
    /// Current state.
    pub state: JobState,
    /// Job name.
    pub name: String,
    /// Authenticated owner, when submitted with credentials.
    pub owner: Option<String>,
    /// `job-state-reasons` keywords (RFC 8011 §5.3.8); empty reports `none`.
    ///
    /// A job that could not print says why here, for example
    /// `document-format-error` or `printer-stopped`.
    pub reasons: Vec<String>,
}

/// Submission failure mapped to an IPP status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubmitError {
    /// Unknown job.
    NotFound,
    /// Admission contention.
    Busy,
    /// The document or request is rejected.
    Rejected(u16),
}
impl SubmitError {
    /// The IPP status code for this failure.
    pub fn status(self) -> u16 {
        match self {
            Self::NotFound => 0x0406,
            Self::Busy => 0x0507,
            Self::Rejected(status) => status,
        }
    }
}

/// Submits completed documents and answers job queries.
///
/// The core facade implements this; tests use an in-memory recorder.
pub trait JobSink: Send + Sync {
    /// Submit a complete document atomically under the server-assigned IPP job
    /// id, or under a sink-allocated id when none was reserved.
    fn submit(
        &self,
        document: SubmittedDocument,
        job_id: Option<u32>,
    ) -> Result<JobInfo, SubmitError>;
    /// Cancel a submitted job.
    fn cancel(&self, job_id: u32) -> Result<(), SubmitError>;
    /// Hold a pending job (pending -> held), when supported.
    ///
    /// The default reports operation-not-supported so existing sinks keep the
    /// earlier behaviour.
    fn hold(&self, _job_id: u32) -> Result<(), SubmitError> {
        Err(SubmitError::Rejected(0x0501))
    }
    /// Release a held job back to pending, when supported.
    fn release(&self, _job_id: u32) -> Result<(), SubmitError> {
        Err(SubmitError::Rejected(0x0501))
    }
    /// Whether the sink implements Hold-Job and Release-Job; gates the
    /// operations-supported advertisement.
    fn supports_hold_release(&self) -> bool {
        false
    }
    /// Fetch a job snapshot.
    fn info(&self, job_id: u32) -> Option<JobInfo>;
    /// List the jobs this sink owns.
    fn list(&self) -> Vec<JobInfo>;
    /// Identify the physical printer (display/flash), when supported.
    fn identify(&self) -> Result<(), SubmitError> {
        Err(SubmitError::Rejected(0x0501))
    }
}

/// Find an operation attribute by name.
pub fn operation_attribute<'a>(request: &'a Request, name: &str) -> Option<&'a Attribute> {
    let (_, operation) = request.groups.first()?;
    operation.iter().find(|attribute| attribute.name == name)
}

/// Find an attribute in the job attribute group.
fn job_attribute<'a>(request: &'a Request, name: &str) -> Option<&'a Attribute> {
    let (_, job) = request
        .groups
        .iter()
        .find(|(group, _)| *group == Group::Job)?;
    job.iter().find(|attribute| attribute.name == name)
}

/// The server's decision for one job-template attribute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttributeDecision<T> {
    /// The submission carries no such attribute.
    Absent,
    /// The supplied value is accepted as-is.
    Accepted(T),
    /// The value was unsupported with fidelity off: the attribute default is
    /// applied and the supplied attribute must be echoed with status 0x0001
    /// (RFC 8011 §B.1.2.1/§B.1.2.2).
    Substituted,
}

impl<T: Copy> AttributeDecision<T> {
    /// The value the submission should apply, when the attribute is present.
    pub fn applied(self, default: T) -> Option<T> {
        match self {
            Self::Absent => None,
            Self::Accepted(value) => Some(value),
            Self::Substituted => Some(default),
        }
    }

    /// Whether the response must report a substitution.
    pub fn substituted(self) -> bool {
        matches!(self, Self::Substituted)
    }
}

/// Parse one job-template attribute against its default.
///
/// With `ipp-attribute-fidelity=false` (the default) an unsupported value is
/// substituted with `default`; with fidelity=true it is an attribute error and
/// the attribute name is returned so the caller can echo it.
fn template_attribute<T: Copy>(
    request: &Request,
    name: &'static str,
    parse: impl Fn(&Attribute) -> Option<T>,
) -> Result<AttributeDecision<T>, &'static str> {
    let fidelity = fidelity(request);
    match job_attribute(request, name) {
        None => Ok(AttributeDecision::Absent),
        Some(attribute) => match parse(attribute) {
            Some(value) => Ok(AttributeDecision::Accepted(value)),
            _ if fidelity => Err(name),
            _ => Ok(AttributeDecision::Substituted),
        },
    }
}

/// The requested copies (RFC 8011 §5.2.5), validated against
/// `copies-supported` (1..=9999); the default is one copy.
pub fn job_copies(request: &Request) -> Result<AttributeDecision<u32>, &'static str> {
    template_attribute(request, "copies", |attribute| {
        match attribute.values.first() {
            Some(Value::Integer(copies)) if (1..=9999).contains(copies) => Some(*copies as u32),
            _ => None,
        }
    })
}

/// The requested orientation (RFC 8011 §5.2.10, a type2 enum): 3 portrait,
/// 4 landscape, 5 reverse-landscape, 6 reverse-portrait; the default is
/// portrait (3).
pub fn job_orientation(request: &Request) -> Result<AttributeDecision<u32>, &'static str> {
    template_attribute(
        request,
        "orientation-requested",
        |attribute| match attribute.values.first() {
            Some(Value::Enum(orientation)) if (3..=6).contains(orientation) => {
                Some(*orientation as u32)
            }
            _ => None,
        },
    )
}

/// A resolved media stock in micrometres.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MediaStock {
    /// Stock width.
    pub width_um: u64,
    /// Stock length; `None` for continuous media.
    pub length_um: Option<u64>,
}

/// The advertised default stock, else the first: applied when a job's media is
/// absent or substituted.
pub fn default_media(media: &[crate::attributes::MediaFacts]) -> Option<MediaStock> {
    crate::attributes::default_media_of(media).map(|stock| MediaStock {
        width_um: stock.width_um,
        length_um: stock.length_um,
    })
}

/// The media stock a submission should apply, given the advertised stocks.
///
/// A job that names no media gets the advertised `media-default` (RFC 8011
/// §5.2.11: a missing attribute takes the printer's default), the same stock a
/// substitution applies. Without an advertised stock the result stays `None`
/// (the printer keeps its current stock) instead of applying a zero-width size
/// the driver rejects.
pub fn applied_media(
    decision: AttributeDecision<MediaStock>,
    media: &[crate::attributes::MediaFacts],
) -> Option<MediaStock> {
    match decision {
        AttributeDecision::Accepted(stock) => Some(stock),
        AttributeDecision::Absent | AttributeDecision::Substituted => default_media(media),
    }
}

/// The requested print quality (RFC 8011 §5.2.13): 3 draft, 4 normal,
/// 5 high; the default is normal (4).
pub fn job_quality(request: &Request) -> Result<AttributeDecision<u32>, &'static str> {
    template_attribute(request, "print-quality", |attribute| {
        match attribute.values.first() {
            Some(Value::Enum(quality)) if (3..=5).contains(quality) => Some(*quality as u32),
            _ => None,
        }
    })
}

/// The requested print scaling (PWG 5100.13 §6.2.5, formerly PWG 5100.16
/// §6.2.2): `auto`, `auto-fit`, `fit`, `fill` or `none`; the default is `auto`.
///
/// Reyin treats `auto` and `auto-fit` as the same downscale-only fit; PWG's
/// `ipp-attribute-fidelity=true` clause (scale up even when the input is
/// smaller) and its auto fill-on-zero-margin case are not implemented.
pub fn job_scaling(request: &Request) -> Result<AttributeDecision<PrintScaling>, &'static str> {
    template_attribute(request, "print-scaling", |attribute| {
        let Some(Value::Keyword(keyword)) = attribute.values.first() else {
            return None;
        };
        match keyword.as_str() {
            "auto" | "auto-fit" => Some(PrintScaling::Auto),
            "fit" => Some(PrintScaling::Fit),
            "fill" => Some(PrintScaling::Fill),
            "none" => Some(PrintScaling::None),
            _ => None,
        }
    })
}

/// The applied job-template attributes and any rejected ones.
pub struct JobTemplate {
    /// Requested copies decision.
    pub copies: AttributeDecision<u32>,
    /// Requested orientation decision (IPP 3..=6).
    pub orientation: AttributeDecision<u32>,
    /// Requested media decision (resolved against the advertised stocks).
    pub media: AttributeDecision<MediaStock>,
    /// The media attribute the submission carried (`media-col` or `media`).
    pub media_name: &'static str,
    /// Requested print quality (3 draft, 4 normal, 5 high).
    pub quality: AttributeDecision<u32>,
    /// Requested print scaling.
    pub scaling: AttributeDecision<PrintScaling>,
}

/// Whether the request sets `ipp-attribute-fidelity=true`.
fn fidelity(request: &Request) -> bool {
    operation_attribute(request, "ipp-attribute-fidelity")
        .and_then(|attribute| match attribute.values.first() {
            Some(Value::Boolean(fidelity)) => Some(*fidelity),
            _ => None,
        })
        .unwrap_or(false)
}

/// The media attribute the request carries (`media-col` wins over `media`).
fn media_attribute_name(request: &Request) -> Option<&'static str> {
    if job_attribute(request, "media-col").is_some() {
        Some("media-col")
    } else if job_attribute(request, "media").is_some() {
        Some("media")
    } else {
        None
    }
}

/// The requested media (PWG 5100.3 `media-col`; RFC 8011 §5.2.11 for `media`),
/// resolved against the printer's advertised stocks.
///
/// `media-col` takes precedence over the `media` keyword when both are present.
/// An unknown stock with fidelity off is substituted with the default stock.
pub fn job_media(
    request: &Request,
    media: &[crate::attributes::MediaFacts],
) -> Result<AttributeDecision<MediaStock>, &'static str> {
    let Some(name) = media_attribute_name(request) else {
        return Ok(AttributeDecision::Absent);
    };
    let attribute = job_attribute(request, name).expect("checked by media_attribute_name");
    match parse_media(name, attribute, media) {
        Some(stock) => Ok(AttributeDecision::Accepted(stock)),
        None if fidelity(request) => Err(name),
        None => Ok(AttributeDecision::Substituted),
    }
}

/// Parse one `media` or `media-col` attribute value into an advertised stock.
fn parse_media(
    name: &str,
    attribute: &Attribute,
    media: &[crate::attributes::MediaFacts],
) -> Option<MediaStock> {
    let stock = media.iter().find(|stock| {
        if name == "media" {
            matches!(
                attribute.values.first(),
                // RFC 8011 §5.2.11: keyword, or a name (up to MAX) for a stock.
                Some(Value::Keyword(value)) | Some(Value::NameWithoutLanguage(value))
                    if value == &stock.pwg_name
            )
        } else {
            media_col_matches(attribute.values.first(), stock)
        }
    })?;
    Some(MediaStock {
        width_um: stock.width_um,
        length_um: stock.length_um,
    })
}

/// Whether a `media-col` value names this stock's `media-size`.
///
/// The comparison is on the advertised resolution (hundredths of a millimetre),
/// so a stock whose size is not a multiple of 10 µm still matches its own
/// advertised entry, and a zero length is the continuous form.
fn media_col_matches(value: Option<&Value>, stock: &crate::attributes::MediaFacts) -> bool {
    let Some(Value::Collection(entries)) = value else {
        return false;
    };
    let (x, y) = media_col_dimensions(entries);
    let (Some(x), Some(y)) = (x, y) else {
        return false;
    };
    if x <= 0 || y < 0 {
        return false;
    }
    crate::attributes::hundredths_mm(stock.width_um) == x
        && crate::attributes::hundredths_mm(stock.length_um.unwrap_or(0)) == y
}

/// The `x-dimension`/`y-dimension` of a media-col's `media-size` collection.
fn media_col_dimensions(entries: &[(String, Value)]) -> (Option<i32>, Option<i32>) {
    let Some((_, Value::Collection(dimensions))) =
        entries.iter().find(|(name, _)| name == "media-size")
    else {
        return (None, None);
    };
    let dimension = |wanted: &str| {
        dimensions
            .iter()
            .find(|(name, _)| name == wanted)
            .and_then(|(_, value)| match value {
                Value::Integer(dimension) => Some(*dimension),
                _ => None,
            })
    };
    (dimension("x-dimension"), dimension("y-dimension"))
}

/// Validate every job-template attribute at once.
///
/// An unsupported value with `ipp-attribute-fidelity=true` is rejected with its
/// attribute name; RFC 8011 §4.1.7 puts every offending attribute in one
/// Unsupported Attributes group, so all rejections are collected together.
pub fn job_template(
    request: &Request,
    media: &[crate::attributes::MediaFacts],
) -> Result<JobTemplate, Vec<&'static str>> {
    let copies = job_copies(request);
    let orientation = job_orientation(request);
    let media = job_media(request, media);
    let quality = job_quality(request);
    let scaling = job_scaling(request);
    let mut rejected = Vec::new();
    if let Err(name) = &copies {
        rejected.push(*name);
    }
    if let Err(name) = &orientation {
        rejected.push(*name);
    }
    if let Err(name) = &media {
        rejected.push(*name);
    }
    if let Err(name) = &quality {
        rejected.push(*name);
    }
    if let Err(name) = &scaling {
        rejected.push(*name);
    }
    if !rejected.is_empty() {
        return Err(rejected);
    }
    // All three are Ok here.
    let media_name = media_attribute_name(request).unwrap_or("media");
    Ok(JobTemplate {
        copies: copies.unwrap_or(AttributeDecision::Absent),
        orientation: orientation.unwrap_or(AttributeDecision::Absent),
        media: media.unwrap_or(AttributeDecision::Absent),
        media_name,
        quality: quality.unwrap_or(AttributeDecision::Absent),
        scaling: scaling.unwrap_or(AttributeDecision::Absent),
    })
}

/// The supplied job-template attributes that a response must echo.
fn supplied(request: &Request, names: &[&str]) -> Vec<Attribute> {
    names
        .iter()
        .filter_map(|name| job_attribute(request, name).cloned())
        .collect()
}

/// Mark an otherwise successful response as carrying substitutions: status
/// `successful-ok-ignored-or-substituted-attributes` (0x0001) with every supplied
/// attribute in one Unsupported Attributes group.
pub fn note_substitution(mut response: Response, request: &Request, names: &[&str]) -> Response {
    response.status = 0x0001;
    let attributes = supplied(request, names);
    if !attributes.is_empty() {
        response.groups.push((Group::Unsupported, attributes));
    }
    response
}

/// The `unsupported attributes` response for rejected attributes.
///
/// RFC 8011 §4.1.7: a `client-error-attributes-or-values-not-supported` reply
/// carries every offending attribute in one Unsupported Attributes group.
pub fn unsupported_attributes(request: &Request, names: &[&str]) -> Response {
    let mut response = status_only(request, 0x040B);
    let attributes = supplied(request, names);
    if !attributes.is_empty() {
        response.groups.push((Group::Unsupported, attributes));
    }
    response
}

/// Read the job id from job-id, or from the trailing segment of job-uri.
pub fn job_id(request: &Request) -> Option<u32> {
    if let Some(attribute) = operation_attribute(request, "job-id")
        && let Some(Value::Integer(id)) = attribute.values.first()
        && *id > 0
    {
        return Some(*id as u32);
    }
    let uri = operation_attribute(request, "job-uri")?;
    let Value::Uri(uri) = uri.values.first()? else {
        return None;
    };
    if let Some((_, query)) = uri.split_once('?') {
        for pair in query.split('&') {
            if let Some(value) = pair.strip_prefix("job-id=") {
                return value.parse().ok();
            }
        }
    }
    uri.rsplit('/').next()?.parse().ok()
}

/// Read the document-format from the operation group.
pub fn document_format(request: &Request) -> Option<String> {
    let attribute = operation_attribute(request, "document-format")?;
    match attribute.values.first()? {
        Value::MimeMediaType(format) => Some(format.clone()),
        _ => None,
    }
}

/// Read the job-name (empty when absent).
pub fn job_name(request: &Request) -> String {
    operation_attribute(request, "job-name")
        .and_then(|attribute| match attribute.values.first()? {
            Value::NameWithoutLanguage(name) => Some(name.clone()),
            _ => None,
        })
        .unwrap_or_default()
}

/// Read requesting-user-name (empty when absent).
pub fn requesting_user(request: &Request) -> Option<String> {
    operation_attribute(request, "requesting-user-name").and_then(|attribute| {
        match attribute.values.first()? {
            Value::NameWithoutLanguage(name) => Some(name.clone()),
            _ => None,
        }
    })
}

fn operation_group() -> Vec<Attribute> {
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

fn job_group(info: &JobInfo, printer_uri: &str, up_time: i32) -> Vec<Attribute> {
    let reasons: Vec<Value> = if info.reasons.is_empty() {
        vec![Value::Keyword("none".into())]
    } else {
        info.reasons
            .iter()
            .map(|reason| Value::Keyword(reason.clone()))
            .collect()
    };
    vec![
        Attribute {
            name: "job-id".into(),
            values: vec![Value::Integer(info.job_id as i32)],
        },
        Attribute {
            name: "job-uri".into(),
            values: vec![Value::Uri(format!("{printer_uri}?job-id={}", info.job_id))],
        },
        Attribute {
            name: "job-state".into(),
            values: vec![Value::Enum(info.state.value())],
        },
        Attribute {
            name: "job-state-reasons".into(),
            values: reasons,
        },
        Attribute {
            name: "job-name".into(),
            values: vec![Value::NameWithoutLanguage(info.name.clone())],
        },
        Attribute {
            name: "job-originating-user-name".into(),
            values: vec![Value::NameWithoutLanguage(
                info.owner
                    .clone()
                    .unwrap_or_else(|| "anonymous".to_string()),
            )],
        },
        Attribute {
            name: "job-printer-uri".into(),
            values: vec![Value::Uri(printer_uri.to_string())],
        },
        Attribute {
            name: "job-printer-up-time".into(),
            values: vec![Value::Integer(up_time)],
        },
        Attribute {
            name: "time-at-creation".into(),
            values: vec![Value::Integer(up_time)],
        },
    ]
}

/// A successful response that reports one job.
pub fn success_job(request: &Request, info: &JobInfo, printer_uri: &str, up_time: i32) -> Response {
    Response {
        version: request.version,
        status: 0x0000,
        request_id: request.request_id,
        groups: vec![
            (Group::Operation, operation_group()),
            (Group::Job, job_group(info, printer_uri, up_time)),
        ],
    }
}

/// A successful response that reports several jobs (one group each).
pub fn success_jobs(
    request: &Request,
    jobs: &[JobInfo],
    printer_uri: &str,
    up_time: i32,
) -> Response {
    let mut groups = vec![(Group::Operation, operation_group())];
    groups.extend(
        jobs.iter()
            .map(|info| (Group::Job, job_group(info, printer_uri, up_time))),
    );
    Response {
        version: request.version,
        status: 0x0000,
        request_id: request.request_id,
        groups,
    }
}

/// A response with only the operation group and a status.
pub fn status_only(request: &Request, status: u16) -> Response {
    Response {
        version: request.version,
        status,
        request_id: request.request_id,
        groups: vec![(Group::Operation, operation_group())],
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::codec::Version;

    fn request_with(attributes: Vec<Attribute>) -> Request {
        Request {
            version: Version::V2_0,
            operation: 0x0002,
            request_id: 5,
            groups: vec![(Group::Operation, attributes)],
            document_offset: 0,
        }
    }

    fn stocks() -> Vec<crate::attributes::MediaFacts> {
        vec![
            crate::attributes::MediaFacts {
                pwg_name: "iso_a6_105x148mm".into(),
                width_um: 105_000,
                length_um: Some(148_000),
                default: false,
            },
            crate::attributes::MediaFacts {
                pwg_name: "custom_102x152mm_102x152mm".into(),
                width_um: 102_000,
                length_um: Some(152_000),
                default: true,
            },
        ]
    }

    #[test]
    fn absent_media_applies_the_advertised_default() {
        let applied = applied_media(AttributeDecision::Absent, &stocks()).unwrap();
        assert_eq!(applied.width_um, 102_000);
        assert_eq!(applied.length_um, Some(152_000));
        assert_eq!(applied_media(AttributeDecision::Absent, &[]), None);
    }

    #[test]
    fn a_job_reports_its_state_reasons() {
        let mut info = JobInfo {
            job_id: 9,
            state: JobState::Aborted,
            name: String::new(),
            owner: None,
            reasons: Vec::new(),
        };
        let request = request_with(Vec::new());
        let reasons = |info: &JobInfo| {
            let response = success_job(&request, info, "ipp://localhost/ipp/print", 1);
            let (_, attributes) = &response.groups[1];
            attributes
                .iter()
                .find(|attribute| attribute.name == "job-state-reasons")
                .unwrap()
                .values
                .clone()
        };
        assert_eq!(reasons(&info), [Value::Keyword("none".into())]);
        info.reasons = vec!["document-format-error".into(), "aborted-by-system".into()];
        assert_eq!(
            reasons(&info),
            [
                Value::Keyword("document-format-error".into()),
                Value::Keyword("aborted-by-system".into())
            ]
        );
    }

    #[test]
    fn extracts_operation_attributes() {
        let request = request_with(vec![
            Attribute {
                name: "job-id".into(),
                values: vec![Value::Integer(7)],
            },
            Attribute {
                name: "document-format".into(),
                values: vec![Value::MimeMediaType("application/octet-stream".into())],
            },
            Attribute {
                name: "job-name".into(),
                values: vec![Value::NameWithoutLanguage("label".into())],
            },
            Attribute {
                name: "requesting-user-name".into(),
                values: vec![Value::NameWithoutLanguage("alice".into())],
            },
        ]);
        assert_eq!(job_id(&request), Some(7));
        assert_eq!(
            document_format(&request),
            Some("application/octet-stream".into())
        );
        assert_eq!(job_name(&request), "label");
        assert_eq!(requesting_user(&request), Some("alice".into()));
    }

    #[test]
    fn media_col_dimensions_read_the_nested_size() {
        let value = Value::Collection(vec![(
            "media-size".to_string(),
            Value::Collection(vec![
                ("x-dimension".to_string(), Value::Integer(10_200)),
                ("y-dimension".to_string(), Value::Integer(15_200)),
            ]),
        )]);
        let Value::Collection(entries) = &value else {
            panic!("collection");
        };
        assert_eq!(media_col_dimensions(entries), (Some(10_200), Some(15_200)));
        // A collection without media-size has no dimensions.
        let Value::Collection(empty) =
            Value::Collection(vec![("media-top-margin".to_string(), Value::Integer(0))])
        else {
            panic!("collection");
        };
        assert_eq!(media_col_dimensions(&empty), (None, None));
        // A non-integer dimension is not read.
        let Value::Collection(bad) = Value::Collection(vec![(
            "media-size".to_string(),
            Value::Collection(vec![(
                "x-dimension".to_string(),
                Value::Keyword("wide".into()),
            )]),
        )]) else {
            panic!("collection");
        };
        assert_eq!(media_col_dimensions(&bad), (None, None));
    }

    #[test]
    fn rejects_invalid_job_ids_and_defaults_names() {
        let request = request_with(vec![Attribute {
            name: "job-id".into(),
            values: vec![Value::Integer(0)],
        }]);
        assert_eq!(job_id(&request), None);
        assert_eq!(job_name(&request), "");
        assert_eq!(requesting_user(&request), None);
        assert_eq!(operation_attribute(&request, "missing"), None);
    }
}
