use reyin_model::transport::{DeviceAddress, TransportKind};

pub(crate) fn make_address(
    vid: u16,
    pid: u16,
    serial: Option<&str>,
    bus: &str,
    ports: &[u8],
) -> DeviceAddress {
    let identity = serial.filter(|s| !s.is_empty()).map_or_else(
        || {
            let ports = ports
                .iter()
                .map(u8::to_string)
                .collect::<Vec<_>>()
                .join(".");
            format!(
                "bus{}-port{}",
                encode(bus),
                if ports.is_empty() { "0".into() } else { ports }
            )
        },
        encode,
    );
    DeviceAddress {
        kind: TransportKind::Usb,
        address: format!("usb:{vid:04x}:{pid:04x}:{identity}"),
    }
}

fn encode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.') {
            encoded.push(char::from(byte));
        } else {
            use std::fmt::Write as _;
            let _ = write!(encoded, "%{byte:02X}");
        }
    }
    encoded
}

#[cfg(test)]
pub(crate) fn address_matches(
    addr: &DeviceAddress,
    vid: u16,
    pid: u16,
    serial: Option<&str>,
    bus: &str,
    ports: &[u8],
) -> bool {
    addr.kind == TransportKind::Usb
        && make_address(vid, pid, serial, bus, ports).address == addr.address
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serial_address_is_stable_and_escaped() {
        let first = make_address(0x0a5f, 0x0181, Some("SN: 12/á"), "1", &[2]);
        let second = make_address(0x0a5f, 0x0181, Some("SN: 12/á"), "9", &[7]);
        assert_eq!(first, second);
        assert_eq!(first.address, "usb:0a5f:0181:SN%3A%2012%2F%C3%A1");
    }

    #[test]
    fn missing_serial_uses_physical_location() {
        let addr = make_address(0x0922, 0x0020, None, "usb:1", &[2, 4]);
        assert_eq!(addr.address, "usb:0922:0020:bususb%3A1-port2.4");
        assert!(address_matches(
            &addr,
            0x0922,
            0x0020,
            None,
            "usb:1",
            &[2, 4]
        ));
        assert!(!address_matches(
            &addr,
            0x0922,
            0x0020,
            None,
            "usb:1",
            &[2, 5]
        ));
    }
}
