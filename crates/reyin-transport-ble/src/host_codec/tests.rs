#![allow(clippy::unwrap_used)]
use serde_json::{Value, json};

use super::*;

/// The pinned wire: the file the Swift tests read too.
fn wire() -> Value {
    serde_json::from_str(include_str!("../../host-wire.json")).unwrap()
}

fn uuid(text: &str) -> Uuid {
    Uuid::parse_str(text).unwrap()
}

const NORDIC: &str = "6e400001-b5a3-f393-e0a9-e50e24dcca9e";
const WRITE: &str = "6e400002-b5a3-f393-e0a9-e50e24dcca9e";
const NOTIFY: &str = "6e400003-b5a3-f393-e0a9-e50e24dcca9e";

#[test]
fn the_limits_are_the_pinned_ones() {
    let limits = &wire()["limits"];
    assert_eq!(limits["max_items"], MAX_ITEMS);
    assert_eq!(limits["max_payload"], lenient::MAX_PAYLOAD);
    assert_eq!(limits["max_id_bytes"], lenient::MAX_ID_BYTES);
    assert_eq!(limits["max_name_chars"], lenient::MAX_NAME_CHARS);
    assert_eq!(limits["scan_max_ms"], MAX_SCAN_MS);
}

#[test]
fn every_request_has_the_pinned_shape_with_or_without_a_request_id() {
    let requests = [
        ("scan", json!(scan(None, &[uuid(NORDIC)], 1500))),
        ("connect", json!(connect(None, "P1", 7))),
        ("discover", json!(on_connection(op::DISCOVER, None, 7))),
        (
            "subscribe",
            json!(on_characteristic(op::SUBSCRIBE, None, 7, uuid(NOTIFY))),
        ),
        (
            "unsubscribe",
            json!(on_characteristic(op::UNSUBSCRIBE, None, 7, uuid(NOTIFY))),
        ),
        ("mtu", json!(mtu(None, 7, 247))),
        ("write", json!(write(None, 7, uuid(WRITE), &[0, 255], true))),
        (
            "read",
            json!(on_characteristic(op::READ, None, 7, uuid(WRITE))),
        ),
        (
            "high_priority",
            json!(on_connection(op::HIGH_PRIORITY, None, 7)),
        ),
        ("disconnect", json!(on_connection(op::DISCONNECT, None, 7))),
    ];
    let pinned = &wire()["requests"];
    assert_eq!(pinned.as_object().unwrap().len(), requests.len());
    for (name, built) in requests {
        assert_eq!(built, pinned[name], "{name}");
        assert_eq!(built["op"], name);
    }
    let with_id = json!(scan(Some(9), &[], 20));
    assert_eq!(
        with_id,
        json!({"op": "scan", "request_id": 9, "services": [], "timeout_ms": 20})
    );
    assert_eq!(
        json!(cancel(9, None)),
        json!({"op": "cancel", "request_id": 9})
    );
    assert_eq!(
        json!(cancel(9, Some(4))),
        json!({"op": "cancel", "request_id": 9, "connection": 4})
    );
}

#[test]
fn both_readers_take_the_pinned_replies_to_the_same_value() {
    let replies = &wire()["replies"];
    let bytes = |name: &str| serde_json::to_vec(&replies[name]).unwrap();

    let scanned = strict::scan(&bytes("scan")).unwrap();
    assert_eq!(lenient::scan(&replies["scan"]), Some(scanned.clone()));
    assert_eq!(scanned[0].services, [uuid(NORDIC)]);

    let table = strict::discover(&bytes("discover")).unwrap();
    assert_eq!(lenient::discover(&replies["discover"]), Some(table.clone()));
    assert!(
        table[0].characteristics[0]
            .properties
            .write_without_response
    );

    assert_eq!(strict::mtu(&bytes("mtu")), Ok(247));
    assert_eq!(lenient::mtu(&replies["mtu"]), Some(247));
    assert_eq!(strict::read_value(&bytes("read")), Ok(vec![1, 2, 3]));
    assert_eq!(lenient::read_value(&replies["read"]), Some(vec![1, 2, 3]));
    assert_eq!(strict::empty(&bytes("empty")), Ok(()));
}

#[test]
fn names_lose_every_hidden_character() {
    let hidden = [
        '\u{0}',
        '\u{7}',
        '\u{AD}',
        '\u{34F}',
        '\u{61C}',
        '\u{180E}',
        '\u{200B}',
        '\u{200F}',
        '\u{2028}',
        '\u{2029}',
        '\u{202A}',
        '\u{202E}',
        '\u{2060}',
        '\u{2062}',
        '\u{2064}',
        '\u{2066}',
        '\u{2069}',
        '\u{FEFF}',
        '\u{115F}',
        '\u{1160}',
        '\u{3164}',
        '\u{FFA0}',
        '\u{206A}',
        '\u{206F}',
        '\u{FFF9}',
        '\u{FFFB}',
        '\u{E0000}',
        '\u{E007F}',
        '\u{FE00}',
        '\u{FE0F}',
        '\u{E0100}',
        '\u{E01EF}',
    ];
    for c in hidden {
        assert_eq!(
            lenient::clean_name(&format!("a{c}b")),
            "ab",
            "U+{:04X}",
            c as u32
        );
    }
    assert_eq!(lenient::clean_name("Zebra ZD-421 é"), "Zebra ZD-421 é");
    assert_eq!(
        lenient::clean_name(&"n".repeat(200)).chars().count(),
        lenient::MAX_NAME_CHARS
    );
}

#[test]
fn the_strict_reader_has_a_size_bound_of_its_own() {
    let mut big = vec![b' '; strict::MAX_INPUT];
    big.extend_from_slice(b"{}");
    assert_eq!(strict::empty(&big), Err(Invalid));
    assert_eq!(strict::empty(b"{}"), Ok(()));
}
