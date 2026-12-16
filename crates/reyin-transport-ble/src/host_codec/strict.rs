//! The strict reader: a reply with any fault is refused whole.
//!
//! Collections enforce their caps while deserializing, so a small hostile input cannot expand
//! into an unbounded vector. The caller bounds the input's size and depth and charges its own
//! memory budget first; this reader only turns bytes into the transport types.

use std::marker::PhantomData;

use serde::de::{self, DeserializeOwned, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use uuid::Uuid;

use super::{Invalid, MAX_ITEMS};
use crate::{DiscoveredPeripheral, GattCharacteristic, GattProperties, GattService};

/// Scalar text cap for ids, names and UUID strings.
pub const MAX_STRING: usize = 4096;
/// Byte-buffer cap. The JSON integer-array encoding costs at most four bytes per element (255
/// plus separator), so 16 KiB of bytes fits a 64 KiB input.
pub const MAX_BYTES: usize = 16 * 1024;

/// The longest reply this reader looks at; callers bound it before this.
pub const MAX_INPUT: usize = 64 * 1024;

/// A sequence that fails instead of growing past N elements.
struct Bounded<T, const N: usize>(Vec<T>);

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
                        return Err(<A::Error as de::Error>::custom("too many host items"));
                    }
                    items.push(item);
                }
                Ok(Bounded(items))
            }
        }
        deserializer.deserialize_seq(Sequence(PhantomData))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScanItem {
    id: String,
    name: Option<String>,
    rssi: Option<i16>,
    services: Bounded<String, MAX_ITEMS>,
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

fn read<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, Invalid> {
    if bytes.len() > MAX_INPUT {
        return Err(Invalid);
    }
    serde_json::from_slice(bytes).map_err(|_| Invalid)
}

fn checked_text(text: &str) -> Result<(), Invalid> {
    if text.len() > MAX_STRING || text.as_bytes().contains(&0) {
        Err(Invalid)
    } else {
        Ok(())
    }
}

/// A UUID in its hyphenated form (any letter case).
fn checked_uuid(text: &str) -> Result<Uuid, Invalid> {
    checked_text(text)?;
    let uuid = Uuid::parse_str(text).map_err(|_| Invalid)?;
    if uuid.hyphenated().to_string() != text.to_ascii_lowercase() {
        return Err(Invalid);
    }
    Ok(uuid)
}

/// The peripherals of a scan reply.
pub fn scan(bytes: &[u8]) -> Result<Vec<DiscoveredPeripheral>, Invalid> {
    let items = read::<Bounded<ScanItem, MAX_ITEMS>>(bytes)?.0;
    let mut found = Vec::with_capacity(items.len());
    for item in items {
        checked_text(&item.id)?;
        if let Some(name) = &item.name {
            checked_text(name)?;
        }
        let services = item
            .services
            .0
            .iter()
            .map(|text| checked_uuid(text))
            .collect::<Result<Vec<_>, _>>()?;
        found.push(DiscoveredPeripheral {
            id: item.id,
            name: item.name,
            rssi: item.rssi,
            services,
        });
    }
    Ok(found)
}

/// The service table of a discover reply.
pub fn discover(bytes: &[u8]) -> Result<Vec<GattService>, Invalid> {
    let services = read::<Bounded<ServiceReply, MAX_ITEMS>>(bytes)?.0;
    services
        .into_iter()
        .map(|service| {
            let characteristics = service
                .characteristics
                .0
                .into_iter()
                .map(|c| {
                    Ok(GattCharacteristic {
                        uuid: checked_uuid(&c.uuid)?,
                        properties: GattProperties {
                            read: c.read,
                            write: c.write,
                            write_without_response: c.write_without_response,
                            notify: c.notify,
                            indicate: c.indicate,
                        },
                    })
                })
                .collect::<Result<Vec<_>, Invalid>>()?;
            Ok(GattService {
                uuid: checked_uuid(&service.uuid)?,
                characteristics,
            })
        })
        .collect()
}

/// The MTU of an mtu reply.
pub fn mtu(bytes: &[u8]) -> Result<u16, Invalid> {
    read::<MtuReply>(bytes).map(|reply| reply.mtu)
}

/// The bytes of a read reply.
pub fn read_value(bytes: &[u8]) -> Result<Vec<u8>, Invalid> {
    read::<ReadReply>(bytes).map(|reply| reply.data.0)
}

/// An acknowledgement: an empty object.
pub fn empty(bytes: &[u8]) -> Result<(), Invalid> {
    read::<EmptyReply>(bytes).map(|_| ())
}
