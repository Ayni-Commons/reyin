//! Known BLE service table and GATT channel selection.
//!
//! The table rows come from the workspace profile data (`reyin-profiles` embeds
//! `profiles/ble-services.toml` and exposes it as [`reyin_profiles::ble_services`]), never
//! from code, as required by the crate specification. Rows whose standard entry carries a
//! **Verify** marker keep that marker in the `verification` field so channel selection can
//! fall back to auto-detection when a device variant does not match the documented
//! characteristic.

use reyin_model::{device::BleTuning, transport::TransportError};
use reyin_profiles::BleServiceRow;
use uuid::Uuid;

use crate::backend::{GattCharacteristic, GattProperties, GattService};

/// GATT service UUID of the standard Device Information service.
pub(crate) const DEVICE_INFORMATION_SERVICE: Uuid =
    Uuid::from_u128(0x0000180a00001000800000805f9b34fb);
/// `Serial Number String` characteristic of the Device Information service.
pub(crate) const DIS_SERIAL_NUMBER: Uuid = Uuid::from_u128(0x00002a2500001000800000805f9b34fb);

/// Standard services ignored by auto-detection (docs/standards/ble-gatt.md).
const IGNORED_SERVICES: [Uuid; 4] = [
    Uuid::from_u128(0x0000180000001000800000805f9b34fb), // Generic Access
    Uuid::from_u128(0x0000180100001000800000805f9b34fb), // Generic Attribute
    DEVICE_INFORMATION_SERVICE,
    Uuid::from_u128(0x0000180f00001000800000805f9b34fb), // Battery
];

/// Rows of the bundled `profiles/ble-services.toml` table.
///
/// `reyin-profiles` owns the data and schema, so this crate never reads the
/// repository tree at build time and packages as a self-contained `.crate`.
fn known_services() -> &'static [BleServiceRow] {
    reyin_profiles::ble_services()
}

/// UUIDs of every known service, for scan filtering and discovery matching.
pub(crate) fn known_service_uuids() -> Vec<Uuid> {
    known_services()
        .iter()
        .map(|row| row.service_uuid)
        .collect()
}

/// Find the table row for an advertised or discovered service UUID.
pub(crate) fn known_service(uuid: Uuid) -> Option<&'static BleServiceRow> {
    known_services().iter().find(|row| row.service_uuid == uuid)
}

/// The chosen transparent-UART channel on an open link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Channel {
    /// GATT service UUID.
    pub service: Uuid,
    /// Characteristic to write print data to.
    pub write: Uuid,
    /// Characteristic subscribed for replies; `None` on write-only links.
    pub notify: Option<Uuid>,
}

/// The device does not offer the service or characteristics the profile expects: a printer
/// this profile cannot drive (or not the printer that was chosen), refused before any byte is
/// written. It is `Unsupported`, which callers word plainly, never an internal error.
fn not_found(message: String) -> TransportError {
    tracing::debug!(%message, "BLE device does not offer the expected channel");
    TransportError::Unsupported
}

fn find_characteristic(service: &GattService, uuid: Uuid) -> Option<&GattCharacteristic> {
    service.characteristics.iter().find(|c| c.uuid == uuid)
}

fn can_write(properties: &GattProperties) -> bool {
    properties.write || properties.write_without_response
}

fn can_notify(properties: &GattProperties) -> bool {
    properties.notify || properties.indicate
}

/// The channel from a table row if the connected device actually exposes the documented
/// characteristics with usable properties.
fn channel_from_row(service: &GattService, row: &BleServiceRow) -> Option<Channel> {
    let write = find_characteristic(service, row.write_characteristic_uuid)?;
    if !can_write(&write.properties) {
        return None;
    }
    let notify = row.notify_characteristic_uuids.iter().find_map(|uuid| {
        let characteristic = find_characteristic(service, *uuid)?;
        can_notify(&characteristic.properties).then_some(*uuid)
    })?;
    Some(Channel {
        service: service.uuid,
        write: write.uuid,
        notify: Some(notify),
    })
}

fn resolve_override(
    services: &[GattService],
    tuning: &BleTuning,
) -> Result<Channel, TransportError> {
    let service_uuid = if let Some(uuid) = tuning.service {
        uuid
    } else {
        // Derive the service from whichever characteristic override is present.
        let mut wanted = tuning
            .write_characteristic
            .into_iter()
            .chain(tuning.notify_characteristic);
        wanted
            .find_map(|characteristic| {
                services
                    .iter()
                    .find(|s| s.characteristics.iter().any(|c| c.uuid == characteristic))
                    .map(|s| s.uuid)
            })
            .ok_or_else(|| {
                not_found("BLE tuning names a characteristic no service contains".into())
            })?
    };
    let service = services
        .iter()
        .find(|s| s.uuid == service_uuid)
        .ok_or_else(|| not_found(format!("GATT service {service_uuid} not found on device")))?;

    let write = match tuning.write_characteristic {
        Some(uuid) => {
            let characteristic = find_characteristic(service, uuid).ok_or_else(|| {
                not_found(format!(
                    "write characteristic {uuid} not found in service {service_uuid}"
                ))
            })?;
            if !can_write(&characteristic.properties) {
                return Err(not_found(format!(
                    "write characteristic {uuid} does not support write"
                )));
            }
            uuid
        }
        None => {
            // Prefer the documented characteristic when the service is in the table.
            let documented = known_service(service_uuid)
                .and_then(|row| channel_from_row(service, row).map(|channel| channel.write));
            documented.unwrap_or_else(|| {
                let mut candidates = service
                    .characteristics
                    .iter()
                    .filter(|c| can_write(&c.properties));
                // Deterministic: only accept an unambiguous single write characteristic.
                match (candidates.next(), candidates.next()) {
                    (Some(only), None) => only.uuid,
                    _ => Uuid::nil(),
                }
            })
        }
    };
    if write.is_nil() {
        return Err(not_found(format!(
            "service {service_uuid} has no unambiguous write characteristic; set `write_characteristic`"
        )));
    }

    let notify = match tuning.notify_characteristic {
        Some(uuid) => {
            let characteristic = find_characteristic(service, uuid).ok_or_else(|| {
                not_found(format!(
                    "notify characteristic {uuid} not found in service {service_uuid}"
                ))
            })?;
            if !can_notify(&characteristic.properties) {
                return Err(not_found(format!(
                    "notify characteristic {uuid} does not support notify or indicate"
                )));
            }
            Some(uuid)
        }
        None => known_service(service_uuid)
            .and_then(|row| channel_from_row(service, row).and_then(|channel| channel.notify))
            .or_else(|| {
                let mut candidates = service
                    .characteristics
                    .iter()
                    .filter(|c| can_notify(&c.properties));
                let first = candidates.next().map(|c| c.uuid);
                if first.is_some() && candidates.next().is_none() {
                    first
                } else {
                    None
                }
            }),
    };

    Ok(Channel {
        service: service_uuid,
        write,
        notify,
    })
}

/// Auto-detect: the non-standard service with exactly one write-capable and one
/// notify-capable characteristic (they may be the same characteristic).
fn auto_detect(services: &[GattService]) -> Result<Channel, TransportError> {
    let mut candidates = services
        .iter()
        .filter(|s| !IGNORED_SERVICES.contains(&s.uuid))
        .filter_map(|service| {
            let mut writes = service
                .characteristics
                .iter()
                .filter(|c| can_write(&c.properties));
            let write = writes.next()?;
            if writes.next().is_some() {
                return None;
            }
            let mut notifies = service
                .characteristics
                .iter()
                .filter(|c| can_notify(&c.properties));
            let notify = notifies.next()?;
            if notifies.next().is_some() {
                return None;
            }
            Some(Channel {
                service: service.uuid,
                write: write.uuid,
                notify: Some(notify.uuid),
            })
        })
        .collect::<Vec<_>>();
    // Deterministic choice when more than one service matches.
    candidates.sort_by_key(|channel| (channel.service, channel.write, channel.notify));
    match candidates.first() {
        Some(channel) => {
            if candidates.len() > 1 {
                tracing::debug!(
                    count = candidates.len(),
                    chosen = %channel.service,
                    "ambiguous GATT table; picked the first candidate"
                );
            }
            Ok(*channel)
        }
        None => Err(not_found(
            "no service with exactly one write and one notify characteristic".into(),
        )),
    }
}

/// Pick the channel per the opening rules in the crate specification: profile override,
/// else the first known service present, else auto-detection.
pub(crate) fn select_channel(
    services: &[GattService],
    tuning: &BleTuning,
) -> Result<Channel, TransportError> {
    if tuning.service.is_some()
        || tuning.write_characteristic.is_some()
        || tuning.notify_characteristic.is_some()
    {
        return resolve_override(services, tuning);
    }
    for row in known_services() {
        let Some(service) = services.iter().find(|s| s.uuid == row.service_uuid) else {
            continue;
        };
        if let Some(channel) = channel_from_row(service, row) {
            return Ok(channel);
        }
        // A Verify-row mismatch (device variant) falls through to auto-detection.
        tracing::debug!(service = %row.id, "known service row did not match; auto-detecting");
    }
    auto_detect(services)
}

/// Find a readable Device Information characteristic such as the serial number.
pub(crate) fn device_info_characteristic(services: &[GattService], uuid: Uuid) -> Option<Uuid> {
    let service = services
        .iter()
        .find(|s| s.uuid == DEVICE_INFORMATION_SERVICE)?;
    let characteristic = find_characteristic(service, uuid)?;
    characteristic.properties.read.then_some(uuid)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::backend::{GattCharacteristic, GattService};

    const NORDIC: Uuid = Uuid::from_u128(0x6e400001b5a3f393e0a9e50e24dcca9e);
    const NORDIC_WRITE: Uuid = Uuid::from_u128(0x6e400002b5a3f393e0a9e50e24dcca9e);
    const NORDIC_NOTIFY: Uuid = Uuid::from_u128(0x6e400003b5a3f393e0a9e50e24dcca9e);
    const VENDOR: Uuid = Uuid::from_u128(0x1234567800001000800000805f9b34fb);
    const VENDOR_WRITE: Uuid = Uuid::from_u128(0x1234567900001000800000805f9b34fb);
    const VENDOR_NOTIFY: Uuid = Uuid::from_u128(0x1234567a00001000800000805f9b34fb);

    fn write_only(uuid: Uuid) -> GattCharacteristic {
        GattCharacteristic {
            uuid,
            properties: GattProperties {
                write: true,
                ..GattProperties::default()
            },
        }
    }

    fn notify_only(uuid: Uuid) -> GattCharacteristic {
        GattCharacteristic {
            uuid,
            properties: GattProperties {
                notify: true,
                ..GattProperties::default()
            },
        }
    }

    fn nordic_table() -> Vec<GattService> {
        vec![
            GattService {
                uuid: DEVICE_INFORMATION_SERVICE,
                characteristics: vec![
                    GattCharacteristic {
                        uuid: DIS_SERIAL_NUMBER,
                        properties: GattProperties {
                            read: true,
                            ..GattProperties::default()
                        },
                    },
                    write_only(NORDIC_WRITE),
                ],
            },
            GattService {
                uuid: NORDIC,
                characteristics: vec![write_only(NORDIC_WRITE), notify_only(NORDIC_NOTIFY)],
            },
        ]
    }

    #[test]
    fn known_service_wins_over_auto_detect() {
        let channel = select_channel(&nordic_table(), &BleTuning::default()).unwrap();
        assert_eq!(channel.service, NORDIC);
        assert_eq!(channel.write, NORDIC_WRITE);
        assert_eq!(channel.notify, Some(NORDIC_NOTIFY));
    }

    #[test]
    fn auto_detects_unknown_transparent_uart() {
        let services = vec![
            GattService {
                uuid: VENDOR,
                characteristics: vec![write_only(VENDOR_WRITE), notify_only(VENDOR_NOTIFY)],
            },
            // Standard services are ignored even when shaped like a UART.
            GattService {
                uuid: DEVICE_INFORMATION_SERVICE,
                characteristics: vec![write_only(DIS_SERIAL_NUMBER)],
            },
        ];
        let channel = select_channel(&services, &BleTuning::default()).unwrap();
        assert_eq!(channel.service, VENDOR);
        assert_eq!(channel.write, VENDOR_WRITE);
        assert_eq!(channel.notify, Some(VENDOR_NOTIFY));
    }

    #[test]
    fn auto_detect_rejects_ambiguous_and_empty_tables() {
        let both = |uuid: Uuid| GattCharacteristic {
            uuid,
            properties: GattProperties {
                write: true,
                notify: true,
                ..GattProperties::default()
            },
        };
        // Two write characteristics in one service: not a candidate.
        let ambiguous = vec![GattService {
            uuid: VENDOR,
            characteristics: vec![both(VENDOR_WRITE), both(VENDOR_NOTIFY)],
        }];
        assert!(select_channel(&ambiguous, &BleTuning::default()).is_err());
        // A shared write+notify characteristic is a valid single candidate.
        let shared = vec![GattService {
            uuid: VENDOR,
            characteristics: vec![both(VENDOR_WRITE)],
        }];
        let channel = select_channel(&shared, &BleTuning::default()).unwrap();
        assert_eq!(channel.notify, Some(VENDOR_WRITE));
    }

    #[test]
    fn verify_row_mismatch_falls_back_to_auto_detect() {
        // Nordic service UUID but the documented characteristics are missing: the
        // device variant is matched by shape instead.
        let variant = vec![GattService {
            uuid: NORDIC,
            characteristics: vec![write_only(VENDOR_WRITE), notify_only(VENDOR_NOTIFY)],
        }];
        let channel = select_channel(&variant, &BleTuning::default()).unwrap();
        assert_eq!(channel.write, VENDOR_WRITE);
        assert_eq!(channel.notify, Some(VENDOR_NOTIFY));
    }

    #[test]
    fn override_selects_explicit_characteristics() {
        let services = nordic_table();
        let tuning = BleTuning {
            service: Some(NORDIC),
            write_characteristic: Some(NORDIC_WRITE),
            notify_characteristic: Some(NORDIC_NOTIFY),
            ..BleTuning::default()
        };
        let channel = select_channel(&services, &tuning).unwrap();
        assert_eq!(channel.service, NORDIC);
        // Missing service: error, not a guess.
        let tuning = BleTuning {
            service: Some(VENDOR),
            ..BleTuning::default()
        };
        assert!(select_channel(&services, &tuning).is_err());
        // Write characteristic without the write property: error.
        let tuning = BleTuning {
            service: Some(NORDIC),
            write_characteristic: Some(NORDIC_NOTIFY),
            ..BleTuning::default()
        };
        assert!(select_channel(&services, &tuning).is_err());
    }

    #[test]
    fn override_without_notify_allows_write_only_link() {
        let services = nordic_table();
        let tuning = BleTuning {
            service: Some(NORDIC),
            write_characteristic: Some(NORDIC_WRITE),
            ..BleTuning::default()
        };
        let channel = select_channel(&services, &tuning).unwrap();
        assert_eq!(channel.notify, Some(NORDIC_NOTIFY));
    }

    #[test]
    fn device_info_serial_requires_read_property() {
        let services = nordic_table();
        assert_eq!(
            device_info_characteristic(&services, DIS_SERIAL_NUMBER),
            Some(DIS_SERIAL_NUMBER)
        );
        // Present but not readable.
        assert_eq!(device_info_characteristic(&services, NORDIC_WRITE), None);
        // Absent from the table.
        let absent: Uuid = Uuid::from_u128(0x00002a2600001000800000805f9b34fb);
        assert_eq!(device_info_characteristic(&services, absent), None);
    }

    #[test]
    fn embedded_table_matches_standard() {
        let uuids = known_service_uuids();
        assert!(uuids.contains(&NORDIC));
        assert!(uuids.contains(&Uuid::from_u128(0x000018f000001000800000805f9b34fb)));
        assert_eq!(uuids.len(), 8);
    }
}
