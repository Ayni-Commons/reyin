#[cfg(any(target_os = "linux", target_os = "macos", windows))]
use reyin_model::transport::{DeviceIds, DiscoveredDevice};

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
use crate::address::make_address;

use crate::backend::CATALOG_VENDORS;

#[derive(Copy, Clone)]
pub(crate) struct InterfaceSummary {
    pub class: u8,
    pub subclass: u8,
    pub protocol: u8,
}

pub(crate) fn is_candidate(vid: u16, interfaces: &[InterfaceSummary]) -> bool {
    CATALOG_VENDORS.contains(&vid)
        || interfaces.iter().any(|interface| {
            interface.class == 0x07
                && interface.subclass == 0x01
                && matches!(interface.protocol, 1..=3)
        })
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(crate) async fn describe(
    info: &nusb::DeviceInfo,
    read_id: bool,
) -> Result<DiscoveredDevice, reyin_model::transport::TransportError> {
    let serial = info
        .get_serial_number_string()
        .await
        .map_err(crate::nusb_backend::map_nusb_error)?;
    let ieee1284 = if read_id {
        match crate::nusb_backend::read_device_id(info).await {
            Ok(id) => id,
            Err(error) => {
                tracing::debug!(error = %error, "could not read IEEE-1284 device ID");
                None
            }
        }
    } else {
        None
    };
    let mut device = describe_parts(
        info.vendor_id(),
        info.product_id(),
        serial,
        ieee1284,
        info.bus_id(),
        info.port_chain(),
    );
    // Strings and the release number come from the OS's enumeration cache: no I/O.
    device.ids.usb_product = info.product_string().map(str::to_owned);
    device.ids.usb_manufacturer = info.manufacturer_string().map(str::to_owned);
    device.ids.usb_bcd_device = Some(info.device_version());
    Ok(device)
}

#[cfg(any(target_os = "linux", target_os = "macos", windows))]
pub(crate) fn describe_parts(
    vid: u16,
    pid: u16,
    serial: Option<String>,
    ieee1284: Option<String>,
    bus: &str,
    ports: &[u8],
) -> DiscoveredDevice {
    DiscoveredDevice {
        address: make_address(vid, pid, serial.as_deref(), bus, ports),
        ids: DeviceIds {
            usb_vid: Some(vid),
            usb_pid: Some(pid),
            ieee1284,
            serial,
            ..DeviceIds::default()
        },
        rssi: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn interface(class: u8, subclass: u8, protocol: u8) -> InterfaceSummary {
        InterfaceSummary {
            class,
            subclass,
            protocol,
        }
    }

    #[test]
    fn accepts_printer_class_and_catalog_vendors() {
        assert!(is_candidate(0x1234, &[interface(7, 1, 2)]));
        assert!(is_candidate(0x1234, &[interface(7, 1, 1)]));
        assert!(is_candidate(0x04f9, &[interface(0xff, 0xff, 0xff)]));
    }

    #[test]
    fn rejects_ipp_usb_and_unlisted_vendor_devices() {
        assert!(!is_candidate(0x1234, &[interface(7, 1, 4)]));
        assert!(!is_candidate(0x1234, &[interface(7, 2, 2)]));
        assert!(!is_candidate(0x1234, &[interface(0xff, 0xff, 0xff)]));
    }
}
