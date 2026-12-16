//! Bounded typed host request/reply codec for the C ABI.
//!
//! The wire itself (request shapes, names, the strict reply reader) is
//! `reyin_transport_ble::host_codec`, shared with the phone app. This module adds what is
//! specific to the C ABI: requests are serialized into a capped 64 KiB JSON buffer charged to a
//! memory budget, and a reply's size, depth and memory charge are checked before it is read.
#![forbid(unsafe_code)]
use crate::budget::{Budget, Reservation};
use reyin_model::{Error, ErrorCode};
use reyin_transport_ble::host_codec::{self as wire, Invalid, op, strict};
use reyin_transport_ble::{DiscoveredPeripheral, GattService};
use serde::Serialize;
use std::{ffi::CString, io::Write};
use uuid::Uuid;

pub(crate) use wire::{MAX_ITEMS, strict::MAX_BYTES, strict::MAX_STRING};

/// Host request/reply JSON cap for one invocation.
pub(crate) const MAX_INPUT: usize = 64 * 1024;
const MAX_DEPTH: usize = 16;

fn invalid() -> Error {
    Error::new(ErrorCode::EInvalidDocument, "invalid FFI host JSON")
}
fn too_large() -> Error {
    Error::new(ErrorCode::EDocumentTooLarge, "FFI host JSON exceeds limit")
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

// Request side only (the reply side is `strict`): a device id must fit and hold no NUL.
fn checked_text(text: &str) -> Result<(), Error> {
    if text.len() > MAX_STRING || text.as_bytes().contains(&0) {
        Err(invalid())
    } else {
        Ok(())
    }
}

pub(crate) fn scan(
    request_id: u64,
    services: &[Uuid],
    timeout_ms: u64,
    budget: &Budget,
) -> Result<RequestJson, Error> {
    if services.len() > MAX_ITEMS || timeout_ms > wire::MAX_SCAN_MS {
        return Err(too_large());
    }
    encode(&wire::scan(Some(request_id), services, timeout_ms), budget)
}

pub(crate) fn connect(
    request_id: u64,
    device_id: &str,
    connection: u64,
    budget: &Budget,
) -> Result<RequestJson, Error> {
    checked_text(device_id)?;
    encode(
        &wire::connect(Some(request_id), device_id, connection),
        budget,
    )
}

pub(crate) fn simple(
    op: &'static str,
    request_id: u64,
    connection: u64,
    budget: &Budget,
) -> Result<RequestJson, Error> {
    encode(
        &wire::on_connection(op, Some(request_id), connection),
        budget,
    )
}
pub(crate) fn discover(
    request_id: u64,
    connection: u64,
    budget: &Budget,
) -> Result<RequestJson, Error> {
    simple(op::DISCOVER, request_id, connection, budget)
}

pub(crate) fn characteristic(
    op: &'static str,
    request_id: u64,
    connection: u64,
    characteristic: Uuid,
    budget: &Budget,
) -> Result<RequestJson, Error> {
    let request = wire::on_characteristic(op, Some(request_id), connection, characteristic);
    encode(&request, budget)
}

pub(crate) fn mtu(
    request_id: u64,
    connection: u64,
    target: u16,
    budget: &Budget,
) -> Result<RequestJson, Error> {
    encode(&wire::mtu(Some(request_id), connection, target), budget)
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
    let request = wire::write(
        Some(request_id),
        connection,
        characteristic,
        data,
        with_response,
    );
    encode(&request, budget)
}

pub(crate) fn cancel(
    original: u64,
    connection: Option<u64>,
    budget: &Budget,
) -> Result<RequestJson, Error> {
    encode(&wire::cancel(original, connection), budget)
}

/// A parsed reply retaining its admission charge through typed consumption.
pub(crate) struct Parsed<T> {
    pub(crate) value: T,
    _admission: Reservation,
}

/// Checks the reply's size and depth, charges the budget, then reads it with `read`.
fn parse_wire<T>(
    bytes: &[u8],
    budget: &Budget,
    read: fn(&[u8]) -> Result<T, Invalid>,
) -> Result<Parsed<T>, Error> {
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
    let value = read(bytes).map_err(|Invalid| invalid())?;
    Ok(Parsed {
        value,
        _admission: admission,
    })
}

pub(crate) fn parse_scan(
    bytes: &[u8],
    budget: &Budget,
) -> Result<Parsed<Vec<DiscoveredPeripheral>>, Error> {
    parse_wire(bytes, budget, strict::scan)
}

pub(crate) fn parse_discover(
    bytes: &[u8],
    budget: &Budget,
) -> Result<Parsed<Vec<GattService>>, Error> {
    parse_wire(bytes, budget, strict::discover)
}

pub(crate) fn parse_mtu(bytes: &[u8], budget: &Budget) -> Result<Parsed<u16>, Error> {
    parse_wire(bytes, budget, strict::mtu)
}

pub(crate) fn parse_read(bytes: &[u8], budget: &Budget) -> Result<Parsed<Vec<u8>>, Error> {
    parse_wire(bytes, budget, strict::read_value)
}

pub(crate) fn parse_empty(bytes: &[u8], budget: &Budget) -> Result<(), Error> {
    parse_wire(bytes, budget, strict::empty).map(|_| ())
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
    fn requests_and_replies_are_the_pinned_wire_with_a_request_id() {
        let pinned: serde_json::Value =
            serde_json::from_str(include_str!("../../reyin-transport-ble/host-wire.json")).unwrap();
        let budget = budget();
        let (nordic, notify, write_uuid) = (
            uuid("6e400001-b5a3-f393-e0a9-e50e24dcca9e"),
            uuid("6e400003-b5a3-f393-e0a9-e50e24dcca9e"),
            uuid("6e400002-b5a3-f393-e0a9-e50e24dcca9e"),
        );
        let requests = [
            ("scan", scan(7, &[nordic], 1500, &budget)),
            ("connect", connect(7, "P1", 7, &budget)),
            ("discover", discover(7, 7, &budget)),
            (
                "subscribe",
                characteristic(op::SUBSCRIBE, 7, 7, notify, &budget),
            ),
            (
                "unsubscribe",
                characteristic(op::UNSUBSCRIBE, 7, 7, notify, &budget),
            ),
            ("mtu", mtu(7, 7, 247, &budget)),
            ("write", write(7, 7, write_uuid, &[0, 255], true, &budget)),
            ("read", characteristic(op::READ, 7, 7, write_uuid, &budget)),
            ("high_priority", simple(op::HIGH_PRIORITY, 7, 7, &budget)),
            ("disconnect", simple(op::DISCONNECT, 7, 7, &budget)),
        ];
        for (name, request) in requests {
            let mut sent: serde_json::Value =
                serde_json::from_str(request.unwrap().text()).unwrap();
            assert_eq!(
                sent.as_object_mut().unwrap().remove("request_id"),
                Some(7.into())
            );
            assert_eq!(sent, pinned["requests"][name], "{name}");
        }
        let bytes = |name: &str| serde_json::to_vec(&pinned["replies"][name]).unwrap();
        assert_eq!(parse_scan(&bytes("scan"), &budget).unwrap().value.len(), 1);
        assert_eq!(
            parse_discover(&bytes("discover"), &budget)
                .unwrap()
                .value
                .len(),
            1
        );
        assert_eq!(parse_mtu(&bytes("mtu"), &budget).unwrap().value, 247);
        assert_eq!(
            parse_read(&bytes("read"), &budget).unwrap().value,
            [1, 2, 3]
        );
        assert!(parse_empty(&bytes("empty"), &budget).is_ok());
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
