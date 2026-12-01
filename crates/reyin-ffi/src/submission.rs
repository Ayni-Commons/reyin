//! Owned byte submissions retain all bridge admission through core handoff.
#![forbid(unsafe_code)]
use crate::{
    budget::{Budget, Reservation},
    input::Input,
    label_admission::{self, Admission},
    wire::{self, Parsed},
};
use reyin_model::{Error, ErrorCode};
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Descriptor {
    format: reyin::DocumentFormat,
}
impl wire::FixedInput for Descriptor {}
// An internally tagged model enum can buffer unknown structured fields. Keep
// this boundary representation fixed/scalar and reject unknown fields directly.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Origin {
    kind: OriginKind,
    job_id: Option<i32>,
    user: Option<String>,
    device: Option<String>,
}
#[derive(serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
enum OriginKind {
    Api,
    Cli,
    Ipp,
    Sync,
}
impl Default for Origin {
    fn default() -> Self {
        Self {
            kind: OriginKind::Api,
            job_id: None,
            user: None,
            device: None,
        }
    }
}
impl Origin {
    fn core(&self) -> Result<reyin::JobOrigin, Error> {
        match self.kind {
            OriginKind::Api
                if self.job_id.is_none() && self.user.is_none() && self.device.is_none() =>
            {
                Ok(reyin::JobOrigin::Api)
            }
            OriginKind::Cli
                if self.job_id.is_none() && self.user.is_none() && self.device.is_none() =>
            {
                Ok(reyin::JobOrigin::Cli)
            }
            OriginKind::Ipp
                if self.device.is_none() && self.user.as_ref().is_none_or(|s| valid_text(s)) =>
            {
                Ok(reyin::JobOrigin::Ipp {
                    job_id: self.job_id.ok_or_else(invalid)?,
                    user: self.user.clone(),
                })
            }
            OriginKind::Sync if self.job_id.is_none() && self.user.is_none() => {
                let device = self
                    .device
                    .as_ref()
                    .filter(|s| valid_text(s))
                    .ok_or_else(invalid)?;
                Ok(reyin::JobOrigin::Sync {
                    device: device.clone(),
                })
            }
            _ => Err(invalid()),
        }
    }
}
#[derive(Default, serde::Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
struct Metadata {
    title: String,
    origin: Origin,
    hold: bool,
    reprint_safe: bool,
    contains_secrets: bool,
    render_time: Option<String>,
}
impl wire::FixedInput for Metadata {}
fn invalid() -> Error {
    Error::new(
        ErrorCode::EInvalidDocument,
        "invalid FFI submission metadata",
    )
}
fn valid_text(text: &str) -> bool {
    text.len() <= 4096 && !text.contains('\0')
}
pub(crate) struct StructuredLabel {
    document: Box<reyin_model::label::LabelDocument>,
    records: Vec<serde_json::Map<String, serde_json::Value>>,
    _lease: Reservation,
    _headroom: Reservation,
}
pub(crate) struct Params {
    descriptor: Option<Parsed<Descriptor>>,
    label: Option<StructuredLabel>,
    options: Parsed<reyin::PrintOptions>,
    metadata: Option<Parsed<Metadata>>,
    render_time: Option<time::OffsetDateTime>,
    origin: reyin::JobOrigin,
}
impl Params {
    pub(crate) fn parse(
        descriptor: &Input,
        options: &Input,
        metadata: Option<&Input>,
        budget: &Budget,
    ) -> Result<Self, Error> {
        let mut parsed_descriptor = None;
        let mut label = None;
        match label_admission::admit(descriptor.bytes(), budget)? {
            Admission::Bytes { .. } => {
                let d = wire::parse_fixed::<Descriptor>(descriptor, budget)?;
                if d.value.format == reyin::DocumentFormat::Label {
                    return Err(Error::unsupported("structured FFI label descriptor"));
                }
                if let reyin::DocumentFormat::Raw(reyin::Language::Other(name)) = &d.value.format
                    && !valid_text(name)
                {
                    return Err(invalid());
                }
                parsed_descriptor = Some(d);
            }
            Admission::Structured {
                document,
                records,
                _lease,
                _headroom,
            } => {
                label = Some(StructuredLabel {
                    document,
                    records,
                    _lease,
                    _headroom,
                });
            }
        }
        let options = wire::parse_fixed::<reyin::PrintOptions>(options, budget)?;
        let metadata = metadata
            .map(|input| wire::parse_fixed::<Metadata>(input, budget))
            .transpose()?;
        let mut render_time = None;
        let mut origin = reyin::JobOrigin::Api;
        if let Some(meta) = &metadata {
            let meta = &meta.value;
            origin = meta.origin.core()?;
            if !valid_text(&meta.title) {
                return Err(invalid());
            }
            if let Some(text) = &meta.render_time {
                if text.len() > 128 {
                    return Err(invalid());
                }
                render_time = Some(
                    time::OffsetDateTime::parse(
                        text,
                        &time::format_description::well_known::Rfc3339,
                    )
                    .map_err(|_| invalid())?,
                );
            }
        }
        if let Some(label) = &label {
            let copies = options.value.copies.unwrap_or(1);
            if copies == 0
                || label
                    .records
                    .len()
                    .max(1)
                    .checked_mul(copies as usize)
                    .is_none_or(|n| n > label_admission::MAX_RECORDS)
            {
                return Err(Error::new(
                    ErrorCode::EDocumentTooLarge,
                    "structured label exceeds limits",
                ));
            }
            if metadata.as_ref().is_some_and(|m| m.value.contains_secrets) {
                return Err(Error::unsupported(
                    "secret label documents are not supported through the C ABI",
                ));
            }
        }
        Ok(Self {
            descriptor: parsed_descriptor,
            label,
            options,
            metadata,
            render_time,
            origin,
        })
    }
    pub(crate) fn owned(self, data: Input) -> Prepared {
        Prepared { params: self, data }
    }
    pub(crate) fn is_structured(&self) -> bool {
        self.label.is_some()
    }
}
pub(crate) struct Prepared {
    params: Params,
    data: Input,
}
impl Prepared {
    pub(crate) fn submit(self, printer: &reyin::blocking::Printer) -> Result<reyin::JobId, Error> {
        let Self { params, data } = self;
        let Params {
            descriptor,
            label,
            options,
            metadata,
            render_time,
            origin,
        } = params;
        // Reservations that must stay alive until core accepts/rejects: the
        // byte-path input charge and the structured-label lease + 80MiB headroom.
        let mut input_charge = None;
        let mut lease = None;
        let mut headroom = None;
        let document = if let Some(label) = label {
            if !data.bytes().is_empty() {
                return Err(invalid());
            }
            lease = Some(label._lease);
            headroom = Some(label._headroom);
            reyin::Document::Label {
                doc: label.document,
                data: label.records,
            }
        } else {
            let (bytes, charge) = data.into_parts();
            input_charge = Some(charge);
            reyin::Document::Bytes {
                format: descriptor
                    .as_ref()
                    .expect("byte descriptor present")
                    .value
                    .format
                    .clone(),
                data: bytes.into(),
            }
        };
        let default = Metadata::default();
        let meta = metadata.as_ref().map(|p| &p.value).unwrap_or(&default);
        // Parsed DTO and document reservations account for decoded/temporary
        // copies, including the structured-label lease and headroom that cover
        // core expansion inside submit_with.
        let _input_charge = input_charge;
        let _lease = lease;
        let _headroom = headroom;
        printer.submit_with(reyin::SubmitRequest {
            document,
            options: options.value.clone(),
            title: meta.title.clone(),
            origin,
            hold: meta.hold,
            reprint_safe: meta.reprint_safe,
            contains_secrets: meta.contains_secrets,
            render_time,
            untrusted_values: false,
            value_source: Default::default(),
        })
    }
}
