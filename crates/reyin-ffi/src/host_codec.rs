//! Bounded typed host request/reply codec.
//!
//! Requests are serialized from fixed structs into a capped 64 KiB JSON buffer.
//! Replies are parsed into closed DTOs whose collections enforce item caps while
//! deserializing, so a small hostile input cannot expand into an unbounded vector.
#![forbid(unsafe_code)]
use crate::budget::{Budget, Reservation};
use reyin_model::{Error, ErrorCode};
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{self, DeserializeOwned, SeqAccess, Visitor},
};
use std::{ffi::CString, io::Write, marker::PhantomData};
use uuid::Uuid;

/// Host request/reply JSON cap for one invocation.
pub(crate) const MAX_INPUT: usize = 64 * 1024;
/// Scalar text cap for ids, names and UUID strings.
pub(crate) const MAX_STRING: usize = 4096;
/// Collection cap for scan, services, characteristics and UUID lists.
pub(crate) const MAX_ITEMS: usize = 256;
/// Byte-buffer cap. The JSON integer-array encoding costs at most four bytes
/// per element (255 plus separator), so 16 KiB of bytes fits the 64 KiB input cap.
pub(crate) const MAX_BYTES: usize = 16 * 1024;
const MAX_DEPTH: usize = 16;

fn invalid() -> Error {
    Error::new(ErrorCode::EInvalidDocument, "invalid FFI host JSON")
}
fn too_large() -> Error {
    Error::new(ErrorCode::EDocumentTooLarge, "FFI host JSON exceeds limit")
}

/// A sequence that fails instead of growing past N elements.
pub(crate) struct Bounded<T, const N: usize>(Vec<T>);
impl<T, const N: usize> Bounded<T, N> {
    fn into_vec(self) -> Vec<T> {
        self.0
    }
}
impl<'de, T: Deserialize<'de>, const N: usize> Deserialize<'de> for Bounded<T, N> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Sequence<T, const N: usize>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>, const N: usize> Visitor<'de> for Sequence<T, N> {
            type Value = Bounded<T, N>;
            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                write!(formatter, "at most {N} items")
            }
            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut sequence: A,
            ) -> Result<Self::Value, A::Error> {
                let mut items = Vec::with_capacity(sequence.size_hint().unwrap_or(0).min(N));
                while let Some(item) = sequence.next_element()? {
                    if items.len() == N {
                        return Err(<A::Error as de::Error>::custom("too many FFI host items"));
                    }
                    items.push(item);
                }
                Ok(Bounded(items))
            }
        }
        deserializer.deserialize_seq(Sequence(PhantomData))
    }
}

struct Writer {
    data: Vec<u8>,
    exceeded: bool,
}
impl Write for Writer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if self
            .data
            .len()
            .checked_add(bytes.len())
            .is_none_or(|length| length > MAX_INPUT)
        {
            self.exceeded = true;
            return Err(std::io::Error::other("FFI host request exceeds limit"));
        }
        self.data.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Serialized request text borrowed by the vtable call; release after it returns.
pub(crate) struct RequestJson {
    text: CString,
    _admission: Reservation,
}
impl RequestJson {
    pub(crate) fn pointer(&self) -> *const std::ffi::c_char {
        self.text.as_ptr()
    }
    pub(crate) fn len(&self) -> usize {
        self.text.as_bytes().len()
    }
    #[cfg(test)]
    pub(crate) fn text(&self) -> &str {
        self.text.to_str().unwrap_or_default()
    }
}

fn encode<T: Serialize>(value: &T, budget: &Budget) -> Result<RequestJson, Error> {
    let admission = budget.reserve(MAX_INPUT + 1)?;
    let mut writer = Writer {
        data: Vec::new(),
        exceeded: false,
    };
    writer
        .data
        .try_reserve_exact(MAX_INPUT.min(4096))
        .map_err(|_| too_large())?;
    serde_json::to_writer(&mut writer, value).map_err(|_| {
        if writer.exceeded {
            too_large()
        } else {
            Error::new(
                ErrorCode::EInternal,
                "FFI host request serialization failed",
            )
        }
    })?;
    let text = CString::new(writer.data).map_err(|_| invalid())?;
    Ok(RequestJson {
        text,
        _admission: admission,
    })
}

fn checked_text(text: &str) -> Result<(), Error> {
    if text.len() > MAX_STRING || text.as_bytes().contains(&0) {
        Err(invalid())
    } else {
        Ok(())
    }
}

fn checked_uuid(text: &str) -> Result<Uuid, Error> {
    checked_text(text)?;
    let uuid = Uuid::parse_str(text).map_err(|_| invalid())?;
    if uuid.hyphenated().to_string() != text.to_ascii_lowercase() {
        return Err(invalid());
    }
    Ok(uuid)
}

#[derive(Serialize)]
struct ScanRequest {
    op: &'static str,
    request_id: u64,
    services: Vec<String>,
    timeout_ms: u64,
}
pub(crate) fn scan(
    request_id: u64,
    services: &[Uuid],
    timeout_ms: u64,
    budget: &Budget,
) -> Result<RequestJson, Error> {
    if services.len() > MAX_ITEMS || timeout_ms > 30_000 {
        return Err(too_large());
    }
    let services = services
        .iter()
        .map(|uuid| uuid.hyphenated().to_string())
        .collect();
    encode(
        &ScanRequest {
            op: "scan",
            request_id,
            services,
            timeout_ms,
        },
        budget,
    )
}

#[derive(Serialize)]
struct ConnectRequest<'a> {
    op: &'static str,
    request_id: u64,
    device_id: &'a str,
    connection: u64,
}
pub(crate) fn connect(
    request_id: u64,
    device_id: &str,
    connection: u64,
    budget: &Budget,
) -> Result<RequestJson, Error> {
    checked_text(device_id)?;
    encode(
        &ConnectRequest {
            op: "connect",
            request_id,
            device_id,
            connection,
        },
        budget,
    )
}

#[derive(Serialize)]
struct ConnectionRequest {
    op: &'static str,
    request_id: u64,
    connection: u64,
}
pub(crate) fn simple(
    op: &'static str,
    request_id: u64,
    connection: u64,
    budget: &Budget,
) -> Result<RequestJson, Error> {
    encode(
        &ConnectionRequest {
            op,
            request_id,
            connection,
        },
        budget,
    )
}
pub(crate) fn discover(
    request_id: u64,
    connection: u64,
    budget: &Budget,
) -> Result<RequestJson, Error> {
    simple("discover", request_id, connection, budget)
}

#[derive(Serialize)]
struct CharacteristicRequest<'a> {
    op: &'static str,
    request_id: u64,
    connection: u64,
    characteristic: &'a str,
}
pub(crate) fn characteristic(
    op: &'static str,
    request_id: u64,
    connection: u64,
    characteristic: Uuid,
    budget: &Budget,
) -> Result<RequestJson, Error> {
    let characteristic = characteristic.hyphenated().to_string();
    encode(
        &CharacteristicRequest {
            op,
            request_id,
            connection,
            characteristic: &characteristic,
        },
        budget,
    )
}

#[derive(Serialize)]
struct MtuRequest {
    op: &'static str,
    request_id: u64,
    connection: u64,
    target: u16,
}
pub(crate) fn mtu(
    request_id: u64,
    connection: u64,
    target: u16,
    budget: &Budget,
) -> Result<RequestJson, Error> {
    encode(
        &MtuRequest {
            op: "mtu",
            request_id,
            connection,
            target,
        },
        budget,
    )
}

#[derive(Serialize)]
struct WriteRequest<'a> {
    op: &'static str,
    request_id: u64,
    connection: u64,
    characteristic: &'a str,
    data: &'a [u8],
    with_response: bool,
}
pub(crate) fn write(
    request_id: u64,
    connection: u64,
    characteristic: Uuid,
    data: &[u8],
    with_response: bool,
    budget: &Budget,
) -> Result<RequestJson, Error> {
    if data.len() > MAX_BYTES {
        return Err(too_large());
    }
    let characteristic = characteristic.hyphenated().to_string();
    encode(
        &WriteRequest {
            op: "write",
            request_id,
            connection,
            characteristic: &characteristic,
            data,
            with_response,
        },
        budget,
    )
}

#[derive(Serialize)]
struct CancelRequest {
    op: &'static str,
    request_id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    connection: Option<u64>,
}
pub(crate) fn cancel(
    original: u64,
    connection: Option<u64>,
    budget: &Budget,
) -> Result<RequestJson, Error> {
    encode(
        &CancelRequest {
            op: "cancel",
            request_id: original,
            connection,
        },
        budget,
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScanItem {
    id: String,
    name: Option<String>,
    rssi: Option<i16>,
    services: Bounded<String, MAX_ITEMS>,
}

pub(crate) struct Discovered {
    pub(crate) id: String,
    pub(crate) name: Option<String>,
    pub(crate) rssi: Option<i16>,
    pub(crate) services: Vec<Uuid>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CharacteristicReply {
    uuid: String,
    read: bool,
    write: bool,
    write_without_response: bool,
    notify: bool,
    indicate: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ServiceReply {
    uuid: String,
    characteristics: Bounded<CharacteristicReply, MAX_ITEMS>,
}

pub(crate) struct Characteristic {
    pub(crate) uuid: Uuid,
    pub(crate) read: bool,
    pub(crate) write: bool,
    pub(crate) write_without_response: bool,
    pub(crate) notify: bool,
    pub(crate) indicate: bool,
}

pub(crate) struct Service {
    pub(crate) uuid: Uuid,
    pub(crate) characteristics: Vec<Characteristic>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MtuReply {
    mtu: u16,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadReply {
    data: Bounded<u8, MAX_BYTES>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EmptyReply {}

/// A parsed reply retaining its admission charge through typed consumption.
pub(crate) struct Parsed<T> {
    pub(crate) value: T,
    _admission: Reservation,
}

fn parse_wire<T: DeserializeOwned>(bytes: &[u8], budget: &Budget) -> Result<Parsed<T>, Error> {
    if bytes.len() > MAX_INPUT {
        return Err(too_large());
    }
    crate::input::check_json_depth(bytes, MAX_INPUT, MAX_DEPTH)?;
    let charge = bytes
        .len()
        .checked_mul(8)
        .and_then(|length| length.checked_add(4096))
        .ok_or_else(too_large)?;
    let admission = budget.reserve(charge)?;
    let value = serde_json::from_slice(bytes).map_err(|_| invalid())?;
    Ok(Parsed {
        value,
        _admission: admission,
    })
}

pub(crate) fn parse_scan(bytes: &[u8], budget: &Budget) -> Result<Parsed<Vec<Discovered>>, Error> {
    let wire = parse_wire::<Bounded<ScanItem, MAX_ITEMS>>(bytes, budget)?;
    let mut items = Vec::with_capacity(wire.value.0.len());
    for item in wire.value.into_vec() {
        checked_text(&item.id)?;
        if let Some(name) = &item.name {
            checked_text(name)?;
        }
        let services = item
            .services
            .into_vec()
            .into_iter()
            .map(|text| checked_uuid(&text))
            .collect::<Result<Vec<_>, _>>()?;
        items.push(Discovered {
            id: item.id,
            name: item.name,
            rssi: item.rssi,
            services,
        });
    }
    Ok(Parsed {
        value: items,
        _admission: wire._admission,
    })
}

pub(crate) fn parse_discover(bytes: &[u8], budget: &Budget) -> Result<Parsed<Vec<Service>>, Error> {
    let wire = parse_wire::<Bounded<ServiceReply, MAX_ITEMS>>(bytes, budget)?;
    let mut services = Vec::with_capacity(wire.value.0.len());
    for service in wire.value.into_vec() {
        let uuid = checked_uuid(&service.uuid)?;
        let mut characteristics = Vec::with_capacity(service.characteristics.0.len());
        for characteristic in service.characteristics.into_vec() {
            characteristics.push(Characteristic {
                uuid: checked_uuid(&characteristic.uuid)?,
                read: characteristic.read,
                write: characteristic.write,
                write_without_response: characteristic.write_without_response,
                notify: characteristic.notify,
                indicate: characteristic.indicate,
            });
        }
        services.push(Service {
            uuid,
            characteristics,
        });
    }
    Ok(Parsed {
        value: services,
        _admission: wire._admission,
    })
}

pub(crate) fn parse_mtu(bytes: &[u8], budget: &Budget) -> Result<Parsed<u16>, Error> {
    let wire = parse_wire::<MtuReply>(bytes, budget)?;
    Ok(Parsed {
        value: wire.value.mtu,
        _admission: wire._admission,
    })
}

pub(crate) fn parse_read(bytes: &[u8], budget: &Budget) -> Result<Parsed<Vec<u8>>, Error> {
    let wire = parse_wire::<ReadReply>(bytes, budget)?;
    Ok(Parsed {
        value: wire.value.data.into_vec(),
        _admission: wire._admission,
    })
}

pub(crate) fn parse_empty(bytes: &[u8], budget: &Budget) -> Result<(), Error> {
    parse_wire::<EmptyReply>(bytes, budget).map(|_| ())
}

/// Fixed nonzero-status categories; host diagnostics are never parsed or logged.
pub(crate) fn status(code: i32) -> Result<(), reyin_model::transport::TransportError> {
    use reyin_model::transport::{PermissionKind, TransportError};
    match code {
        0 => Ok(()),
        1 => Err(TransportError::Timeout),
        2 => Err(TransportError::Gone),
        3 => Err(TransportError::Busy("host busy".into())),
        4 => Err(TransportError::Permission(PermissionKind::Bluetooth)),
        _ => Err(TransportError::Io(std::io::Error::other(
            "host operation failed",
        ))),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::budget::Counter;

    fn budget() -> Budget {
        Budget::new(Counter::new(1 << 20), 1 << 20)
    }
    fn uuid(text: &str) -> Uuid {
        Uuid::parse_str(text).unwrap()
    }

    #[test]
    fn requests_use_the_documented_shapes_and_release_admission() {
        let budget = budget();
        let request = scan(
            7,
            &[uuid("6e400001-b5a3-f393-e0a9-e50e24dcca9e")],
            1500,
            &budget,
        )
        .unwrap();
        let value: serde_json::Value = serde_json::from_str(request.text()).unwrap();
        assert_eq!(value["op"], "scan");
        assert_eq!(value["request_id"], 7);
        assert_eq!(value["timeout_ms"], 1500);
        assert_eq!(value["services"][0], "6e400001-b5a3-f393-e0a9-e50e24dcca9e");
        drop(request);
        assert!(budget.reserve(1 << 20).is_ok());

        let cancel = cancel(9, Some(4), &budget).unwrap();
        let value: serde_json::Value = serde_json::from_str(cancel.text()).unwrap();
        assert_eq!(value["op"], "cancel");
        assert_eq!(value["request_id"], 9);
        assert_eq!(value["connection"], 4);

        let write = write(
            3,
            4,
            uuid("6e400002-b5a3-f393-e0a9-e50e24dcca9e"),
            &[0, 255],
            true,
            &budget,
        )
        .unwrap();
        let value: serde_json::Value = serde_json::from_str(write.text()).unwrap();
        assert_eq!(value["with_response"], true);
        assert_eq!(value["data"], serde_json::json!([0, 255]));
    }

    #[test]
    fn scan_reply_is_typed_and_validated() {
        let budget = budget();
        let source = br#"[{"id":"aa","name":"QL","rssi":-40,"services":["6e400001-b5a3-f393-e0a9-e50e24dcca9e"]}]"#;
        let parsed = parse_scan(source, &budget).unwrap();
        assert_eq!(parsed.value.len(), 1);
        assert_eq!(parsed.value[0].id, "aa");
        assert_eq!(parsed.value[0].name.as_deref(), Some("QL"));
        assert_eq!(parsed.value[0].rssi, Some(-40));
        assert_eq!(
            parsed.value[0].services,
            vec![uuid("6e400001-b5a3-f393-e0a9-e50e24dcca9e")]
        );
        drop(parsed);
        assert!(budget.reserve(1 << 20).is_ok());
        assert!(parse_scan(br#"{"id":"aa"}"#, &budget).is_err());
        assert!(parse_scan(br#"[{"id":"aa","extra":1}]"#, &budget).is_err());
        assert!(
            parse_scan(
                br#"[{"id":"aa","services":["6E400001-B5A3-F393-E0A9-E50E24DCCA9E"]}]"#,
                &budget
            )
            .is_ok(),
            "canonical uppercase text is accepted"
        );
        assert!(
            parse_scan(
                br#"[{"id":"aa","services":["6e400001b5a3f393e0a9e50e24dcca9e"]}]"#,
                &budget
            )
            .is_err(),
            "non-hyphenated UUID text is rejected"
        );
    }

    #[test]
    fn collections_fail_at_the_cap_instead_of_growing() {
        let budget = budget();
        let mut items = String::from("[");
        for index in 0..=MAX_ITEMS {
            if index > 0 {
                items.push(',');
            }
            items.push_str(r#"{"id":"x","services":[]}"#);
        }
        items.push(']');
        assert_eq!(
            parse_scan(items.as_bytes(), &budget).err().unwrap().code,
            ErrorCode::EInvalidDocument
        );
        assert!(budget.reserve(1 << 20).is_ok());

        let mut data = String::from(r#"{"data":["#);
        for index in 0..=MAX_BYTES {
            if index > 0 {
                data.push(',');
            }
            data.push('0');
        }
        data.push_str("]}");
        assert_eq!(
            parse_read(data.as_bytes(), &budget).err().unwrap().code,
            ErrorCode::EInvalidDocument
        );
    }

    #[test]
    fn hostile_sizes_depths_and_unknown_fields_fail_closed() {
        let budget = budget();
        let mut deep = String::new();
        for _ in 0..=MAX_DEPTH {
            deep.push('[');
        }
        for _ in 0..=MAX_DEPTH {
            deep.push(']');
        }
        assert!(parse_scan(deep.as_bytes(), &budget).is_err());
        let oversized = vec![b' '; MAX_INPUT + 1];
        assert_eq!(
            parse_empty(&oversized, &budget).err().unwrap().code,
            ErrorCode::EDocumentTooLarge
        );
        assert!(parse_empty(br#"{"unexpected":true}"#, &budget).is_err());
        assert!(parse_empty(br#"{}"#, &budget).is_ok());
        assert_eq!(parse_mtu(br#"{"mtu":247}"#, &budget).unwrap().value, 247);
        assert!(parse_mtu(br#"{"mtu":70000}"#, &budget).is_err());
        assert_eq!(
            parse_discover(
                br#"[{"uuid":"6e400001-b5a3-f393-e0a9-e50e24dcca9e","characteristics":[{"uuid":"6e400002-b5a3-f393-e0a9-e50e24dcca9e","read":true,"write":false,"write_without_response":true,"notify":false,"indicate":false}]}]"#,
                &budget
            )
            .unwrap()
            .value
            .len(),
            1
        );
    }

    #[test]
    fn nonzero_status_maps_to_fixed_transport_categories() {
        use reyin_model::transport::TransportError;
        assert!(status(0).is_ok());
        assert!(matches!(status(1), Err(TransportError::Timeout)));
        assert!(matches!(status(2), Err(TransportError::Gone)));
        assert!(matches!(status(3), Err(TransportError::Busy(_))));
        assert!(matches!(status(4), Err(TransportError::Permission(_))));
        assert!(matches!(status(99), Err(TransportError::Io(_))));
    }
}
