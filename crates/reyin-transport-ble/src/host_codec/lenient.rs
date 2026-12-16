//! The lenient reader: a faulty advert is skipped alone and the rest are shown.
//!
//! It reads a value the caller has already parsed and bounded in size. Collections are capped
//! at [`MAX_ITEMS`], payloads at [`MAX_PAYLOAD`] bytes, and texts are cleaned. A service table
//! is the exception to leniency: it is refused whole, because a connection whose
//! characteristics cannot be trusted is of no use.

use serde_json::Value;
use uuid::Uuid;

use super::MAX_ITEMS;
use crate::{DiscoveredPeripheral, GattCharacteristic, GattProperties, GattService};

/// The longest write, read or notification payload: the ATT value limit.
pub const MAX_PAYLOAD: usize = 512;
/// Longest platform id (a UUID text on Apple systems).
pub const MAX_ID_BYTES: usize = 128;
/// Longest shown name.
pub const MAX_NAME_CHARS: usize = 64;
/// The smallest and largest ATT MTU (Bluetooth Core Spec Vol 3 Part F, 3.2.8).
pub const MTU_RANGE: std::ops::RangeInclusive<u16> = 23..=512;

/// Text that is a plain, bounded identifier: not empty, short, and free of control characters.
#[must_use]
pub fn plain(text: &str, max_bytes: usize) -> bool {
    !text.is_empty() && text.len() <= max_bytes && !text.chars().any(char::is_control)
}

/// Characters a name may not carry: controls, the bidirectional overrides and isolates, the
/// invisible format characters (zero width, the word joiner to the deprecated format controls,
/// the soft hyphen, the Mongolian vowel separator, the combining grapheme joiner, direction
/// marks, the Arabic letter mark, the byte order mark, the Hangul fillers, variation selectors,
/// interlinear annotation marks and tag characters) and the line and paragraph separators.
fn is_hidden(c: char) -> bool {
    c.is_control()
        || ('\u{202A}'..='\u{202E}').contains(&c)
        || ('\u{2066}'..='\u{2069}').contains(&c)
        || ('\u{200B}'..='\u{200F}').contains(&c)
        || ('\u{2060}'..='\u{206F}').contains(&c)
        || ('\u{FE00}'..='\u{FE0F}').contains(&c)
        || ('\u{FFF9}'..='\u{FFFB}').contains(&c)
        || ('\u{E0000}'..='\u{E007F}').contains(&c)
        || ('\u{E0100}'..='\u{E01EF}').contains(&c)
        || matches!(
            c,
            '\u{00AD}'
                | '\u{034F}'
                | '\u{061C}'
                | '\u{115F}'
                | '\u{1160}'
                | '\u{180E}'
                | '\u{3164}'
                | '\u{FEFF}'
                | '\u{FFA0}'
                | '\u{2028}'
                | '\u{2029}'
        )
}

/// A name for display: the hidden characters dropped, then shortened.
#[must_use]
pub fn clean_name(text: &str) -> String {
    text.chars()
        .filter(|c| !is_hidden(*c))
        .take(MAX_NAME_CHARS)
        .collect()
}

fn uuid_of(value: &Value) -> Option<Uuid> {
    value.as_str().and_then(|text| Uuid::parse_str(text).ok())
}

/// A JSON array of at most [`MAX_ITEMS`] items.
fn capped(value: Option<&Value>) -> Option<&Vec<Value>> {
    value
        .and_then(Value::as_array)
        .filter(|items| items.len() <= MAX_ITEMS)
}

/// One advertised peripheral, or `None` when it is malformed.
fn peripheral(item: &Value) -> Option<DiscoveredPeripheral> {
    let id = item
        .get("id")?
        .as_str()
        .filter(|id| plain(id, MAX_ID_BYTES))?;
    let name = item
        .get("name")
        .and_then(Value::as_str)
        .map(clean_name)
        .filter(|name| !name.is_empty());
    let rssi = item
        .get("rssi")
        .and_then(Value::as_i64)
        .and_then(|rssi| i16::try_from(rssi).ok());
    let services = capped(item.get("services"))?
        .iter()
        .map(uuid_of)
        .collect::<Option<Vec<Uuid>>>()?;
    Some(DiscoveredPeripheral {
        id: id.to_string(),
        name,
        rssi,
        services,
    })
}

/// The peripherals of a scan reply, each id once (the first wins), or `None` when the reply is
/// not an array of at most [`MAX_ITEMS`] items. A reply over the cap is refused, not cut. The
/// native side keeps its reply under the limit by stopping at a full budget, so peripherals
/// that appear after the budget is full are dropped there and never reach this reader.
#[must_use]
pub fn scan(reply: &Value) -> Option<Vec<DiscoveredPeripheral>> {
    let mut found: Vec<DiscoveredPeripheral> = Vec::new();
    for item in capped(Some(reply))?.iter().filter_map(peripheral) {
        if !found.iter().any(|seen| seen.id == item.id) {
            found.push(item);
        }
    }
    Some(found)
}

/// The service table of a connected device, or `None` when any part of it is broken.
#[must_use]
pub fn discover(reply: &Value) -> Option<Vec<GattService>> {
    capped(Some(reply))?
        .iter()
        .map(|service| {
            let characteristics = capped(service.get("characteristics"))?
                .iter()
                .map(|c| {
                    let flag = |name: &str| c.get(name).and_then(Value::as_bool).unwrap_or(false);
                    Some(GattCharacteristic {
                        uuid: uuid_of(c.get("uuid")?)?,
                        properties: GattProperties {
                            read: flag("read"),
                            write: flag("write"),
                            write_without_response: flag("write_without_response"),
                            notify: flag("notify"),
                            indicate: flag("indicate"),
                        },
                    })
                })
                .collect::<Option<Vec<_>>>()?;
            Some(GattService {
                uuid: uuid_of(service.get("uuid")?)?,
                characteristics,
            })
        })
        .collect()
}

/// The MTU of an mtu reply, when it lies in [`MTU_RANGE`].
#[must_use]
pub fn mtu(reply: &Value) -> Option<u16> {
    reply
        .get("mtu")
        .and_then(Value::as_u64)
        .and_then(|mtu| u16::try_from(mtu).ok())
        .filter(|mtu| MTU_RANGE.contains(mtu))
}

/// The bytes of a read reply, at most [`MAX_PAYLOAD`] of them.
#[must_use]
pub fn read_value(reply: &Value) -> Option<Vec<u8>> {
    reply
        .get("data")
        .and_then(Value::as_array)
        .filter(|items| items.len() <= MAX_PAYLOAD)?
        .iter()
        .map(|b| b.as_u64().and_then(|b| u8::try_from(b).ok()))
        .collect()
}
