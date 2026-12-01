//! Bluetooth device address parsing and stable address formatting.

use reyin_model::transport::{DeviceAddress, TransportError, TransportKind};

/// A 48-bit Bluetooth device address.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct BtAddr([u8; 6]);

impl BtAddr {
    /// Wrap raw address bytes, most significant byte first as printed.
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    pub(crate) fn new(bytes: [u8; 6]) -> Self {
        Self(bytes)
    }

    /// Parse `AA:BB:CC:DD:EE:FF` (case-insensitive hex).
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let mut bytes = [0u8; 6];
        let mut parts = text.split(':');
        for byte in &mut bytes {
            let part = parts.next()?;
            if part.len() != 2 {
                return None;
            }
            *byte = u8::from_str_radix(part, 16).ok()?;
        }
        if parts.next().is_some() {
            return None;
        }
        Some(Self(bytes))
    }

    /// Raw address bytes, most significant byte first as printed.
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    pub(crate) fn bytes(self) -> [u8; 6] {
        self.0
    }

    /// Canonical `AA:BB:CC:DD:EE:FF` rendering used inside addresses and serials.
    pub(crate) fn to_colon_hex(self) -> String {
        format!(
            "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
            self.0[0], self.0[1], self.0[2], self.0[3], self.0[4], self.0[5]
        )
    }
}

/// Build the stable reyin address for a Bluetooth device.
pub(crate) fn device_address(addr: BtAddr) -> DeviceAddress {
    DeviceAddress {
        kind: TransportKind::BtClassic,
        address: format!("bt:{}", addr.to_colon_hex()),
    }
}

/// Validate a [`DeviceAddress`] of kind [`TransportKind::BtClassic`] and extract the address.
pub(crate) fn parse_device_address(address: &DeviceAddress) -> Result<BtAddr, TransportError> {
    if address.kind != TransportKind::BtClassic {
        return Err(TransportError::Unsupported);
    }
    let text = address
        .address
        .strip_prefix("bt:")
        .ok_or(TransportError::Gone)?;
    BtAddr::parse(text).ok_or(TransportError::Gone)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn parses_colon_hex_addresses() {
        let addr = BtAddr::parse("AA:BB:CC:DD:EE:FF").unwrap();
        assert_eq!(addr.bytes(), [0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]);
        assert_eq!(addr.to_colon_hex(), "AA:BB:CC:DD:EE:FF");
        let lower = BtAddr::parse("aa:bb:cc:dd:ee:ff").unwrap();
        assert_eq!(lower, addr);
    }

    #[test]
    fn rejects_malformed_addresses() {
        assert!(BtAddr::parse("AA:BB:CC:DD:EE").is_none());
        assert!(BtAddr::parse("AA:BB:CC:DD:EE:FF:00").is_none());
        assert!(BtAddr::parse("AA:BB:CC:DD:EE:FG").is_none());
        assert!(BtAddr::parse("AABB:CC:DD:EE:FF").is_none());
        assert!(BtAddr::parse("").is_none());
    }

    #[test]
    fn device_addresses_round_trip() {
        let addr = BtAddr::parse("11:22:33:44:55:66").unwrap();
        let device = device_address(addr);
        assert_eq!(device.address, "bt:11:22:33:44:55:66");
        assert_eq!(parse_device_address(&device).unwrap(), addr);
    }

    #[test]
    fn wrong_kind_is_unsupported_and_wrong_text_is_gone() {
        let usb = DeviceAddress {
            kind: TransportKind::Usb,
            address: "bt:11:22:33:44:55:66".into(),
        };
        assert!(matches!(
            parse_device_address(&usb),
            Err(TransportError::Unsupported)
        ));
        let bad = DeviceAddress {
            kind: TransportKind::BtClassic,
            address: "bt:not-an-address".into(),
        };
        assert!(matches!(
            parse_device_address(&bad),
            Err(TransportError::Gone)
        ));
    }
}
