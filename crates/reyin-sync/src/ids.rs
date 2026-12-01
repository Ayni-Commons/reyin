//! Identifiers used by the sync protocol.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use rand_core::{OsRng, RngCore};
use ulid::Ulid;

use crate::error::SyncError;

macro_rules! id_type {
    ($name:ident, $doc:expr) => {
        #[doc = $doc]
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(Ulid);

        impl $name {
            /// A random id (a ULID, so it sorts by creation time).
            pub fn random() -> Self {
                Self(Ulid::new())
            }

            /// The 26-character ULID text form.
            pub fn as_str(&self) -> String {
                self.0.to_string()
            }

            /// Raw bytes, used in protocol domains.
            pub fn to_bytes(self) -> [u8; 16] {
                self.0.to_bytes()
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}", self.0)
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}({})", stringify!($name), self.0)
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(&self.0.to_string())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let text = String::deserialize(deserializer)?;
                text.parse().map_err(serde::de::Error::custom)
            }
        }

        impl FromStr for $name {
            type Err = SyncError;

            fn from_str(text: &str) -> Result<Self, Self::Err> {
                if text.len() != 26 || !text.is_ascii() {
                    return Err(SyncError::InvalidData(format!(
                        "{} must be a 26-character ULID",
                        stringify!($name)
                    )));
                }
                Ulid::from_string(text).map(Self).map_err(|_| {
                    SyncError::InvalidData(format!("invalid {}: {text}", stringify!($name)))
                })
            }
        }
    };
}

id_type!(
    WorkspaceId,
    "A workspace: a shared set of devices and items."
);
id_type!(DeviceId, "A device: one installed app or daemon.");
id_type!(
    ItemId,
    "One library item (label, template, media, settings, profile, folder)."
);

/// A random workspace id (ULID), also used as the HKDF salt for item keys.
pub fn random_workspace_id() -> WorkspaceId {
    WorkspaceId::random()
}

/// A random device id.
pub fn random_device_id() -> DeviceId {
    DeviceId::random()
}

/// Fill 32 bytes from the OS random source.
pub fn random_key() -> [u8; 32] {
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    bytes
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn ids_round_trip_the_ulid_text_form() {
        let id = ItemId::random();
        let text = id.as_str();
        assert_eq!(text.len(), 26);
        assert_eq!(ItemId::from_str(&text).unwrap(), id);
        assert!(ItemId::from_str("not-an-id").is_err());
        assert!(ItemId::from_str("0000000000000000000000000I").is_err());
    }

    #[test]
    fn random_keys_differ() {
        assert_ne!(random_key(), random_key());
    }
}
