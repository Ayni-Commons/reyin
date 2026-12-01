//! Shared discovery helpers.

use reyin_model::transport::{DeviceIds, DiscoveredDevice};

use crate::address::{BtAddr, device_address};

/// Build the discovery record for a paired device.
///
/// `DeviceIds::bt_name` comes from the OS device name and `serial` is the
/// Bluetooth address, which is the stable identity across pairings.
pub(crate) fn describe(addr: BtAddr, name: Option<String>, rssi: Option<i16>) -> DiscoveredDevice {
    DiscoveredDevice {
        address: device_address(addr),
        ids: DeviceIds {
            bt_name: name,
            serial: Some(addr.to_colon_hex()),
            ..DeviceIds::default()
        },
        rssi,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::address::BtAddr;

    #[test]
    fn describe_fills_bt_name_and_serial() {
        let addr = BtAddr::parse("AA:BB:CC:DD:EE:FF").unwrap();
        let device = describe(addr, Some("Zebra ZQ".to_string()), Some(-42));
        assert_eq!(device.address.address, "bt:AA:BB:CC:DD:EE:FF");
        assert_eq!(device.ids.bt_name.as_deref(), Some("Zebra ZQ"));
        assert_eq!(device.ids.serial.as_deref(), Some("AA:BB:CC:DD:EE:FF"));
        assert_eq!(device.rssi, Some(-42));
        assert_eq!(device.ids.usb_vid, None);
    }

    #[test]
    fn describe_tolerates_missing_name_and_rssi() {
        let addr = BtAddr::parse("00:11:22:33:44:55").unwrap();
        let device = describe(addr, None, None);
        assert_eq!(device.ids.bt_name, None);
        assert_eq!(device.ids.serial.as_deref(), Some("00:11:22:33:44:55"));
        assert_eq!(device.rssi, None);
    }
}
