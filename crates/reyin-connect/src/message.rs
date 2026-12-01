//! Non-offer relay messages: control operations and connector reports.
//!
//! Every signed server message body is parsed here with explicit bounds; the
//! envelope, signature, sequence and freshness checks live in the session.

use ciborium::Value;

use reyin_channel::EndpointPolicy;

use crate::cert::RevocationList;
use crate::codec::{
    CodecError, as_array, as_bool, as_bytes, as_i64, as_text, bounded_text, field, fixed_bytes,
    map_entries,
};
use crate::policy::ServerPolicy;

/// Maximum byte length of an id-like field (job, printer, request, code).
pub const MAX_ID_LEN: usize = 256;
/// Maximum byte length of a sync hub URL.
pub const MAX_HUB_URL_LEN: usize = 2048;
/// Maximum byte length of a sync ticket (a signed JWT).
pub const MAX_TICKET_LEN: usize = 16 * 1024;
/// Maximum number of printers announced in one inventory frame.
pub const MAX_INVENTORY_PRINTERS: usize = 256;
/// Maximum media dimension accepted from the relay, in micrometres (1 m).
pub const MAX_MEDIA_UM: i64 = 1_000_000;

/// Message parse or build failure.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum MessageError {
    /// The body does not have the required shape.
    #[error("malformed message")]
    Malformed,
    /// A field is outside its accepted bounds.
    #[error("message field out of range: {0}")]
    Bounds(&'static str),
    /// CBOR codec failure.
    #[error("codec: {0}")]
    Codec(#[from] CodecError),
}

/// Media metadata carried by an offer or a status report.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaMeta {
    /// Width in micrometres.
    pub width_um: i64,
    /// Length in micrometres; absent for continuous media.
    pub length_um: Option<i64>,
}

impl MediaMeta {
    /// Parse and bound-check media metadata.
    pub fn parse(value: &Value) -> Result<Self, MessageError> {
        let map = map_entries(value).ok_or(MessageError::Malformed)?;
        let width_um = field(map, "width_um")
            .and_then(as_i64)
            .ok_or(MessageError::Malformed)?;
        if !(1..=MAX_MEDIA_UM).contains(&width_um) {
            return Err(MessageError::Bounds("media width_um"));
        }
        let length_um = match field(map, "length_um") {
            None | Some(Value::Null) => None,
            Some(value) => {
                let length = as_i64(value).ok_or(MessageError::Malformed)?;
                if !(1..=MAX_MEDIA_UM).contains(&length) {
                    return Err(MessageError::Bounds("media length_um"));
                }
                Some(length)
            }
        };
        Ok(Self {
            width_um,
            length_um,
        })
    }

    /// The wire value.
    pub fn value(&self) -> Value {
        let mut entries = vec![(
            Value::Text("width_um".into()),
            Value::Integer(self.width_um.into()),
        )];
        if let Some(length) = self.length_um {
            entries.push((
                Value::Text("length_um".into()),
                Value::Integer(length.into()),
            ));
        }
        Value::Map(entries)
    }
}

/// A job cancellation request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JobCancel {
    /// Relay job id.
    pub job_id: String,
}

impl JobCancel {
    /// Parse a job cancellation body.
    pub fn parse(body: &Value) -> Result<Self, MessageError> {
        let map = map_entries(body).ok_or(MessageError::Malformed)?;
        Ok(Self {
            job_id: id_field(map, "job_id")?,
        })
    }
}

/// A printer status query, with probe when the relay asks for capabilities.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrinterQuery {
    /// Correlation id echoed in the reply.
    pub request: String,
    /// Target printer uid.
    pub printer_uid: String,
    /// Also report capabilities.
    pub probe: bool,
}

impl PrinterQuery {
    /// Parse a printer query body.
    pub fn parse(body: &Value) -> Result<Self, MessageError> {
        let map = map_entries(body).ok_or(MessageError::Malformed)?;
        Ok(Self {
            request: id_field(map, "request")?,
            printer_uid: id_field(map, "printer_uid")?,
            probe: match field(map, "probe") {
                None | Some(Value::Null) => false,
                Some(value) => as_bool(value).ok_or(MessageError::Malformed)?,
            },
        })
    }
}

/// Settings a relay may apply remotely. Every field is optional; absent fields
/// are left unchanged on the printer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RemoteSettings {
    /// Media width in micrometres.
    pub width_um: Option<i64>,
    /// Media length in micrometres; None keeps the current length.
    pub length_um: Option<i64>,
    /// Darkness, 0..=100 percent.
    pub darkness_pct: Option<i64>,
    /// Speed in tenths of an inch per second.
    pub speed_ips_x10: Option<i64>,
    /// Number of copies.
    pub copies: Option<i64>,
}

impl RemoteSettings {
    /// Parse and bound-check remote settings.
    pub fn parse(value: &Value) -> Result<Self, MessageError> {
        let map = map_entries(value).ok_or(MessageError::Malformed)?;
        let range = |key: &str, min: i64, max: i64, label: &'static str| match field(map, key) {
            None | Some(Value::Null) => Ok(None),
            Some(value) => {
                let number = as_i64(value).ok_or(MessageError::Malformed)?;
                if !(min..=max).contains(&number) {
                    return Err(MessageError::Bounds(label));
                }
                Ok(Some(number))
            }
        };
        let settings = Self {
            width_um: range("width_um", 1, MAX_MEDIA_UM, "settings width_um")?,
            length_um: range("length_um", 1, MAX_MEDIA_UM, "settings length_um")?,
            darkness_pct: range("darkness_pct", 0, 100, "settings darkness_pct")?,
            speed_ips_x10: range("speed_ips_x10", 1, 500, "settings speed_ips_x10")?,
            copies: range("copies", 1, 1000, "settings copies")?,
        };
        if settings.width_um.is_none()
            && settings.length_um.is_none()
            && settings.darkness_pct.is_none()
            && settings.speed_ips_x10.is_none()
            && settings.copies.is_none()
        {
            return Err(MessageError::Bounds("settings are empty"));
        }
        if settings.length_um.is_some() && settings.width_um.is_none() {
            return Err(MessageError::Bounds("settings length_um without width_um"));
        }
        Ok(settings)
    }

    /// The wire value.
    pub fn value(&self) -> Value {
        let mut entries = Vec::new();
        let mut push = |key: &str, number: Option<i64>| {
            if let Some(number) = number {
                entries.push((Value::Text(key.to_string()), Value::Integer(number.into())));
            }
        };
        push("width_um", self.width_um);
        push("length_um", self.length_um);
        push("darkness_pct", self.darkness_pct);
        push("speed_ips_x10", self.speed_ips_x10);
        push("copies", self.copies);
        Value::Map(entries)
    }
}

/// A remote settings request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrinterSettings {
    /// Correlation id echoed in the reply.
    pub request: String,
    /// Target printer uid.
    pub printer_uid: String,
    /// Requested settings.
    pub settings: RemoteSettings,
}

impl PrinterSettings {
    /// Parse a remote settings body.
    pub fn parse(body: &Value) -> Result<Self, MessageError> {
        let map = map_entries(body).ok_or(MessageError::Malformed)?;
        Ok(Self {
            request: id_field(map, "request")?,
            printer_uid: id_field(map, "printer_uid")?,
            settings: RemoteSettings::parse(
                field(map, "settings").ok_or(MessageError::Malformed)?,
            )?,
        })
    }
}

/// A policy push.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PolicyPush {
    /// The new server policy.
    pub policy: ServerPolicy,
}

impl PolicyPush {
    /// Parse a policy push body.
    pub fn parse(body: &Value) -> Result<Self, MessageError> {
        let map = map_entries(body).ok_or(MessageError::Malformed)?;
        Ok(Self {
            policy: ServerPolicy::parse(field(map, "policy").ok_or(MessageError::Malformed)?)?,
        })
    }
}

/// A revocation-list push, signed by a status key or the root key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CrlPush {
    /// The new list.
    pub crl: RevocationList,
    /// Signature over the list's canonical bytes.
    pub signature: [u8; 64],
}

impl CrlPush {
    /// Parse a status.crl push body.
    pub fn parse(body: &Value) -> Result<Self, MessageError> {
        let map = map_entries(body).ok_or(MessageError::Malformed)?;
        Ok(Self {
            crl: RevocationList::parse(field(map, "crl").ok_or(MessageError::Malformed)?)
                .map_err(|_| MessageError::Malformed)?,
            signature: field(map, "sig")
                .and_then(fixed_bytes::<64>)
                .ok_or(MessageError::Malformed)?,
        })
    }

    /// The wire value.
    pub fn value(&self) -> Value {
        Value::Map(vec![
            (Value::Text("crl".into()), self.crl.value()),
            (
                Value::Text("sig".into()),
                Value::Bytes(self.signature.to_vec()),
            ),
        ])
    }
}

/// A sync hub ticket issued by the relay for this connector.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncTicket {
    /// Sync hub base URL.
    pub hub: String,
    /// Opaque JWT the sync client presents to the hub.
    pub ticket: String,
    /// Expiry in Unix seconds.
    pub expires_at: i64,
}

impl SyncTicket {
    /// Parse a sync.ticket body.
    pub fn parse(body: &Value) -> Result<Self, MessageError> {
        let map = map_entries(body).ok_or(MessageError::Malformed)?;
        let hub = bounded_text(
            field(map, "hub").ok_or(MessageError::Malformed)?,
            MAX_HUB_URL_LEN,
        )
        .ok_or(MessageError::Bounds("sync hub URL"))?;
        check_hub_url(&hub)?;
        let ticket = bounded_text(
            field(map, "ticket").ok_or(MessageError::Malformed)?,
            MAX_TICKET_LEN,
        )
        .ok_or(MessageError::Bounds("sync ticket"))?;
        if ticket.is_empty() {
            return Err(MessageError::Bounds("sync ticket"));
        }
        let expires_at = field(map, "expires_at")
            .and_then(as_i64)
            .ok_or(MessageError::Malformed)?;
        if expires_at <= 0 {
            return Err(MessageError::Bounds("sync ticket expiry"));
        }
        Ok(Self {
            hub,
            ticket,
            expires_at,
        })
    }

    /// The wire value.
    pub fn value(&self) -> Value {
        Value::Map(vec![
            (Value::Text("hub".into()), Value::Text(self.hub.clone())),
            (
                Value::Text("ticket".into()),
                Value::Text(self.ticket.clone()),
            ),
            (
                Value::Text("expires_at".into()),
                Value::Integer(self.expires_at.into()),
            ),
        ])
    }
}

/// The hub URL of a sync ticket comes from the relay (network input): it goes through the
/// shared endpoint policy like every other endpoint (CH-2): `wss`/`https` always, `ws`/`http`
/// only at a literal loopback address (never the name `localhost`), no user information.
fn check_hub_url(hub: &str) -> Result<(), MessageError> {
    let scheme = hub
        .split_once("://")
        .map(|(scheme, _)| scheme.to_ascii_lowercase());
    let checked = match scheme.as_deref() {
        Some("ws" | "wss") => EndpointPolicy::check_websocket(hub, false),
        Some("http" | "https") => EndpointPolicy::check_http(hub, false),
        _ => return Err(MessageError::Bounds("sync hub URL scheme")),
    };
    checked
        .map(|_| ())
        .map_err(|_| MessageError::Bounds("sync hub URL scheme"))
}

/// An unsigned ping frame.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Ping {
    /// Opaque nonce echoed in the pong.
    pub nonce: Option<Vec<u8>>,
}

impl Ping {
    /// Parse a ping frame.
    pub fn parse(frame: &Value) -> Result<Self, MessageError> {
        let map = map_entries(frame).ok_or(MessageError::Malformed)?;
        let nonce = match field(map, "nonce") {
            None | Some(Value::Null) => None,
            Some(value) => {
                let bytes = as_bytes(value).ok_or(MessageError::Malformed)?;
                if bytes.len() > 64 {
                    return Err(MessageError::Bounds("ping nonce"));
                }
                Some(bytes.to_vec())
            }
        };
        Ok(Self { nonce })
    }
}

/// An unsigned relay error frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelayError {
    /// Stable error code, either an ErrorCode string or a protocol code.
    pub code: String,
    /// Correlation id of the request that failed, when the relay names one.
    pub request: Option<String>,
}

impl RelayError {
    /// Parse an error frame.
    pub fn parse(frame: &Value) -> Result<Self, MessageError> {
        let map = map_entries(frame).ok_or(MessageError::Malformed)?;
        let code = bounded_text(
            field(map, "code").ok_or(MessageError::Malformed)?,
            MAX_ID_LEN,
        )
        .ok_or(MessageError::Bounds("error code"))?;
        if code.is_empty() {
            return Err(MessageError::Bounds("error code"));
        }
        let request = match field(map, "request") {
            None | Some(Value::Null) => None,
            Some(value) => {
                Some(bounded_text(value, MAX_ID_LEN).ok_or(MessageError::Bounds("error request"))?)
            }
        };
        Ok(Self { code, request })
    }

    /// The wire value.
    pub fn value(&self) -> Value {
        let mut entries = vec![
            (Value::Text("t".into()), Value::Text("error".into())),
            (Value::Text("code".into()), Value::Text(self.code.clone())),
        ];
        if let Some(request) = &self.request {
            entries.push((Value::Text("request".into()), Value::Text(request.clone())));
        }
        Value::Map(entries)
    }
}

/// A signed control message body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Control {
    /// job.cancel
    Cancel(JobCancel),
    /// printer.query
    Query(PrinterQuery),
    /// printer.settings
    Settings(PrinterSettings),
    /// policy
    Policy(PolicyPush),
    /// status.crl
    Crl(CrlPush),
    /// sync.ticket
    Ticket(SyncTicket),
}

impl Control {
    /// Parse a control body by message type.
    pub fn parse(kind: &str, body: &Value) -> Result<Self, MessageError> {
        Ok(match kind {
            "job.cancel" => Self::Cancel(JobCancel::parse(body)?),
            "printer.query" => Self::Query(PrinterQuery::parse(body)?),
            "printer.settings" => Self::Settings(PrinterSettings::parse(body)?),
            "policy" => Self::Policy(PolicyPush::parse(body)?),
            "status.crl" => Self::Crl(CrlPush::parse(body)?),
            "sync.ticket" => Self::Ticket(SyncTicket::parse(body)?),
            other => {
                return Err(MessageError::Bounds(if other.is_empty() {
                    "message type"
                } else {
                    "unsupported message type"
                }));
            }
        })
    }
}

/// One printer entry in an inventory frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InventoryPrinter {
    /// Stable printer uid.
    pub printer_uid: String,
    /// Display name.
    pub name: String,
    /// Device profile id.
    pub profile_id: String,
    /// Current printer state keyword.
    pub state: String,
}

/// Build an inventory frame.
pub fn inventory_frame(printers: &[InventoryPrinter]) -> Value {
    let entries = printers
        .iter()
        .take(MAX_INVENTORY_PRINTERS)
        .map(|printer| {
            Value::Map(vec![
                (
                    Value::Text("printer_uid".into()),
                    Value::Text(printer.printer_uid.clone()),
                ),
                (
                    Value::Text("name".into()),
                    Value::Text(printer.name.clone()),
                ),
                (
                    Value::Text("profile_id".into()),
                    Value::Text(printer.profile_id.clone()),
                ),
                (
                    Value::Text("state".into()),
                    Value::Text(printer.state.clone()),
                ),
            ])
        })
        .collect();
    Value::Map(vec![
        (Value::Text("t".into()), Value::Text("inventory".into())),
        (Value::Text("printers".into()), Value::Array(entries)),
    ])
}

/// Media reported by a status reply.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StatusMedia {
    /// Width in micrometres.
    pub width_um: Option<i64>,
    /// Length in micrometres.
    pub length_um: Option<i64>,
    /// Media kind keyword.
    pub kind: Option<String>,
    /// Tracking keyword.
    pub tracking: Option<String>,
    /// Vendor code reported by the printer.
    pub vendor_code: Option<String>,
}

impl StatusMedia {
    fn value(&self) -> Value {
        let mut entries = Vec::new();
        if let Some(width) = self.width_um {
            entries.push((Value::Text("width_um".into()), Value::Integer(width.into())));
        }
        if let Some(length) = self.length_um {
            entries.push((
                Value::Text("length_um".into()),
                Value::Integer(length.into()),
            ));
        }
        if let Some(kind) = &self.kind {
            entries.push((Value::Text("kind".into()), Value::Text(kind.clone())));
        }
        if let Some(tracking) = &self.tracking {
            entries.push((
                Value::Text("tracking".into()),
                Value::Text(tracking.clone()),
            ));
        }
        if let Some(vendor_code) = &self.vendor_code {
            entries.push((
                Value::Text("vendor_code".into()),
                Value::Text(vendor_code.clone()),
            ));
        }
        Value::Map(entries)
    }
}

/// A status reply body.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StatusReport {
    /// Correlation id from the query.
    pub request: String,
    /// Printer uid.
    pub printer_uid: String,
    /// Printer state keyword.
    pub state: String,
    /// State reasons, as IPP keywords.
    pub reasons: Vec<String>,
    /// Loaded media, when known.
    pub media: Option<StatusMedia>,
    /// Odometer, when reported.
    pub labels_printed: Option<u64>,
    /// Labels still queued, when reported.
    pub batch_remaining: Option<u32>,
    /// Capabilities, only on a probe reply.
    pub capabilities: Option<Value>,
}

/// Build a status reply frame.
pub fn status_frame(report: &StatusReport) -> Value {
    let mut entries = vec![
        (Value::Text("t".into()), Value::Text("status".into())),
        (
            Value::Text("request".into()),
            Value::Text(report.request.clone()),
        ),
        (
            Value::Text("printer_uid".into()),
            Value::Text(report.printer_uid.clone()),
        ),
        (
            Value::Text("state".into()),
            Value::Text(report.state.clone()),
        ),
        (
            Value::Text("reasons".into()),
            Value::Array(
                report
                    .reasons
                    .iter()
                    .take(MAX_INVENTORY_PRINTERS)
                    .cloned()
                    .map(Value::Text)
                    .collect(),
            ),
        ),
    ];
    if let Some(media) = &report.media {
        entries.push((Value::Text("media".into()), media.value()));
    }
    if let Some(labels) = report.labels_printed {
        entries.push((
            Value::Text("labels_printed".into()),
            Value::Integer(labels.into()),
        ));
    }
    if let Some(remaining) = report.batch_remaining {
        entries.push((
            Value::Text("batch_remaining".into()),
            Value::Integer(remaining.into()),
        ));
    }
    if let Some(capabilities) = &report.capabilities {
        entries.push((Value::Text("capabilities".into()), capabilities.clone()));
    }
    Value::Map(entries)
}

/// Build a status reply that reports a failure for a request.
pub fn status_error_frame(request: &str, code: &str) -> Value {
    Value::Map(vec![
        (Value::Text("t".into()), Value::Text("status".into())),
        (
            Value::Text("request".into()),
            Value::Text(request.to_string()),
        ),
        (Value::Text("error".into()), Value::Text(code.to_string())),
    ])
}

/// Build a job.accept frame.
pub fn job_accept_frame(job_id: &str) -> Value {
    Value::Map(vec![
        (Value::Text("t".into()), Value::Text("job.accept".into())),
        (
            Value::Text("job_id".into()),
            Value::Text(job_id.to_string()),
        ),
    ])
}

/// Build a job.reject frame.
pub fn job_reject_frame(job_id: &str, code: &str) -> Value {
    Value::Map(vec![
        (Value::Text("t".into()), Value::Text("job.reject".into())),
        (
            Value::Text("job_id".into()),
            Value::Text(job_id.to_string()),
        ),
        (Value::Text("code".into()), Value::Text(code.to_string())),
    ])
}

/// A job state report.
#[derive(Clone, Debug, PartialEq)]
pub struct JobUpdate {
    /// Relay job id.
    pub job_id: String,
    /// Job state, using the reyin-model JobState serde name.
    pub state: String,
    /// Pause reason value, using the reyin-model PauseReason serde shape.
    pub pause_reason: Option<Value>,
    /// Labels written to the printer.
    pub labels_sent: u32,
    /// Labels confirmed.
    pub labels_confirmed: u32,
}

/// Build a job.update frame.
pub fn job_update_frame(update: &JobUpdate) -> Value {
    let mut entries = vec![
        (Value::Text("t".into()), Value::Text("job.update".into())),
        (
            Value::Text("job_id".into()),
            Value::Text(update.job_id.clone()),
        ),
        (
            Value::Text("state".into()),
            Value::Text(update.state.clone()),
        ),
        (
            Value::Text("labels_sent".into()),
            Value::Integer(update.labels_sent.into()),
        ),
        (
            Value::Text("labels_confirmed".into()),
            Value::Integer(update.labels_confirmed.into()),
        ),
    ];
    if let Some(reason) = &update.pause_reason {
        entries.push((Value::Text("pause_reason".into()), reason.clone()));
    }
    Value::Map(entries)
}

/// Build a sync.ticket_request frame.
pub fn sync_ticket_request_frame(request: &str) -> Value {
    Value::Map(vec![
        (
            Value::Text("t".into()),
            Value::Text("sync.ticket_request".into()),
        ),
        (
            Value::Text("request".into()),
            Value::Text(request.to_string()),
        ),
    ])
}

/// Build a pong frame.
pub fn pong_frame(nonce: Option<&[u8]>) -> Value {
    let mut entries = vec![(Value::Text("t".into()), Value::Text("pong".into()))];
    if let Some(nonce) = nonce {
        entries.push((Value::Text("nonce".into()), Value::Bytes(nonce.to_vec())));
    }
    Value::Map(entries)
}

fn id_field(map: &[(Value, Value)], key: &str) -> Result<String, MessageError> {
    let text = bounded_text(field(map, key).ok_or(MessageError::Malformed)?, MAX_ID_LEN)
        .ok_or(MessageError::Bounds("id field"))?;
    if text.is_empty() {
        return Err(MessageError::Bounds("empty id field"));
    }
    Ok(text)
}

/// True when the value is an array whose entries are all text.
pub fn text_array(value: &Value) -> Option<Vec<String>> {
    as_array(value)?
        .iter()
        .map(|item| as_text(item).map(str::to_string))
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn media_and_settings_are_bounded() {
        let media = MediaMeta::parse(&Value::Map(vec![
            (
                Value::Text("width_um".into()),
                Value::Integer(50_000.into()),
            ),
            (
                Value::Text("length_um".into()),
                Value::Integer(40_000.into()),
            ),
        ]))
        .unwrap();
        assert_eq!(media.width_um, 50_000);
        assert_eq!(media.length_um, Some(40_000));
        assert_eq!(MediaMeta::parse(&media.value()).unwrap(), media);

        let zero = Value::Map(vec![(
            Value::Text("width_um".into()),
            Value::Integer(0.into()),
        )]);
        assert!(matches!(
            MediaMeta::parse(&zero),
            Err(MessageError::Bounds(_))
        ));
        let huge = Value::Map(vec![(
            Value::Text("width_um".into()),
            Value::Integer((MAX_MEDIA_UM + 1).into()),
        )]);
        assert!(matches!(
            MediaMeta::parse(&huge),
            Err(MessageError::Bounds(_))
        ));

        let settings = RemoteSettings::parse(&Value::Map(vec![(
            Value::Text("darkness_pct".into()),
            Value::Integer(150.into()),
        )]));
        assert!(matches!(settings, Err(MessageError::Bounds(_))));
        let empty = RemoteSettings::parse(&Value::Map(Vec::new()));
        assert!(matches!(empty, Err(MessageError::Bounds(_))));
        let length_only = RemoteSettings::parse(&Value::Map(vec![(
            Value::Text("length_um".into()),
            Value::Integer(10.into()),
        )]));
        assert!(matches!(length_only, Err(MessageError::Bounds(_))));
        let ok = RemoteSettings {
            width_um: Some(50_000),
            length_um: None,
            darkness_pct: Some(20),
            speed_ips_x10: None,
            copies: Some(2),
        };
        assert_eq!(RemoteSettings::parse(&ok.value()).unwrap(), ok);
    }

    #[test]
    fn sync_ticket_requires_tls_or_loopback_and_bounded_values() {
        let ok = SyncTicket {
            hub: "https://sync.example/v1".into(),
            ticket: "header.payload.signature".into(),
            expires_at: 2_000,
        };
        assert_eq!(SyncTicket::parse(&ok.value()).unwrap(), ok);
        let loopback = SyncTicket {
            hub: "ws://127.0.0.1:9000/sync".into(),
            ..ok.clone()
        };
        assert!(SyncTicket::parse(&loopback.value()).is_ok());
        let insecure = SyncTicket {
            hub: "ws://sync.example/sync".into(),
            ..ok.clone()
        };
        assert!(matches!(
            SyncTicket::parse(&insecure.value()),
            Err(MessageError::Bounds(_))
        ));
        // the name localhost and odd spellings are refused; a literal loopback address passes
        for refused in [
            "ws://localhost/sync",
            "http://localhost:9000/v1",
            "ws://127.1/sync",
            "wss://user@sync.example/sync",
            "ws://LOCALHOST/sync",
            "ftp://sync.example/",
        ] {
            let ticket = SyncTicket {
                hub: refused.into(),
                ..ok.clone()
            };
            assert!(
                matches!(
                    SyncTicket::parse(&ticket.value()),
                    Err(MessageError::Bounds(_))
                ),
                "{refused}"
            );
        }
        for accepted in [
            "ws://[::1]:9000/sync",
            "http://127.0.0.1:9000/v1",
            "wss://sync.example/sync",
        ] {
            let ticket = SyncTicket {
                hub: accepted.into(),
                ..ok.clone()
            };
            assert!(SyncTicket::parse(&ticket.value()).is_ok(), "{accepted}");
        }
        let long_ticket = SyncTicket {
            ticket: "a".repeat(MAX_TICKET_LEN + 1),
            ..ok
        };
        assert!(matches!(
            SyncTicket::parse(&long_ticket.value()),
            Err(MessageError::Bounds(_))
        ));
    }

    #[test]
    fn control_dispatch_rejects_unknown_and_malformed_bodies() {
        assert!(matches!(
            Control::parse("job.offer", &Value::Null),
            Err(MessageError::Bounds(_))
        ));
        assert!(matches!(
            Control::parse("job.cancel", &Value::Map(Vec::new())),
            Err(MessageError::Malformed)
        ));
        let cancel = Control::parse(
            "job.cancel",
            &Value::Map(vec![(
                Value::Text("job_id".into()),
                Value::Text("job-1".into()),
            )]),
        )
        .unwrap();
        assert_eq!(
            cancel,
            Control::Cancel(JobCancel {
                job_id: "job-1".into()
            })
        );
    }

    #[test]
    fn ping_and_error_frames_round_trip() {
        let ping = Value::Map(vec![
            (Value::Text("t".into()), Value::Text("ping".into())),
            (Value::Text("nonce".into()), Value::Bytes(vec![1, 2, 3])),
        ]);
        assert_eq!(Ping::parse(&ping).unwrap().nonce, Some(vec![1, 2, 3]));
        assert_eq!(
            Ping::parse(&Value::Null).unwrap_err(),
            MessageError::Malformed
        );
        let pong = pong_frame(Some(&[1, 2, 3]));
        assert!(matches!(pong, Value::Map(_)));

        let error = RelayError {
            code: "E_POLICY".into(),
            request: Some("r1".into()),
        };
        assert_eq!(RelayError::parse(&error.value()).unwrap(), error);
        let bare = Value::Map(vec![(
            Value::Text("code".into()),
            Value::Text("E_SIG".into()),
        )]);
        assert_eq!(
            RelayError::parse(&bare).unwrap(),
            RelayError {
                code: "E_SIG".into(),
                request: None
            }
        );
    }

    #[test]
    fn status_and_inventory_frames_carry_expected_fields() {
        let inventory = inventory_frame(&[InventoryPrinter {
            printer_uid: "p1".into(),
            name: "Printer".into(),
            profile_id: "zebra-zd421-203".into(),
            state: "idle".into(),
        }]);
        let entries = map_entries(&inventory).unwrap();
        assert_eq!(as_text(field(entries, "t").unwrap()), Some("inventory"));
        assert_eq!(
            as_array(field(entries, "printers").unwrap()).unwrap().len(),
            1
        );

        let report = StatusReport {
            request: "r1".into(),
            printer_uid: "p1".into(),
            state: "idle".into(),
            reasons: vec!["media-low".into()],
            media: Some(StatusMedia {
                width_um: Some(50_000),
                ..StatusMedia::default()
            }),
            labels_printed: Some(7),
            batch_remaining: None,
            capabilities: Some(Value::Map(Vec::new())),
        };
        let frame = status_frame(&report);
        let entries = map_entries(&frame).unwrap();
        assert_eq!(as_text(field(entries, "t").unwrap()), Some("status"));
        assert!(field(entries, "capabilities").is_some());
        let error = status_error_frame("r1", "E_POLICY");
        assert_eq!(
            as_text(field(map_entries(&error).unwrap(), "error").unwrap()),
            Some("E_POLICY")
        );
    }
}
