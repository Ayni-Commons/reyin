//! Serial Port Profile constants and discovery filtering shared by all platform shims.
//!
//! Values trace to the Bluetooth Assigned Numbers (service class UUID `0x1101`
//! for SPP) and the Bluetooth Core Specification: an RFCOMM server channel
//! number ranges from 1 to 30, and the Class of Device major device class
//! occupies bits 8..=12 of the 24-bit class field.

/// SPP service class UUID `00001101-0000-1000-8000-00805F9B34FB` as a `u128`.
#[cfg(any(target_os = "linux", windows, test))]
pub(crate) const SPP_SERVICE_CLASS_UUID: u128 = 0x0000_1101_0000_1000_8000_0080_5F9B_34FB;

/// The 16-bit short form of the SPP service class UUID.
#[cfg(any(target_os = "macos", test))]
pub(crate) const SPP_SERVICE_CLASS_UUID16: u16 = 0x1101;

/// Smallest RFCOMM server channel number.
#[cfg(any(target_os = "macos", windows, test))]
pub(crate) const RFCOMM_CHANNEL_MIN: u8 = 1;

/// Largest RFCOMM server channel number.
#[cfg(any(target_os = "macos", windows, test))]
pub(crate) const RFCOMM_CHANNEL_MAX: u8 = 30;

/// Class of Device major device class value for `Imaging`.
///
/// Bluetooth Assigned Numbers, "CoD Major Device Classes": `0x06`.
#[cfg(any(target_os = "linux", target_os = "macos", windows, test))]
pub(crate) const COD_MAJOR_IMAGING: u8 = 0x06;

/// Extract the major device class (bits 8..=12) from a Class of Device value.
#[cfg(any(target_os = "linux", target_os = "macos", windows, test))]
pub(crate) fn cod_major_class(class_of_device: u32) -> u8 {
    ((class_of_device >> 8) & 0x1F) as u8
}

/// Whether a discovered device should be offered as a printer candidate.
///
/// Keeps devices whose SDP records include SPP or whose Class of Device major
/// class is `Imaging` (covers printers that do not advertise names clearly).
#[cfg(any(target_os = "linux", target_os = "macos", windows, test))]
pub(crate) fn is_printer_candidate(has_spp_service: bool, class_of_device: Option<u32>) -> bool {
    has_spp_service
        || class_of_device
            .map(|cod| cod_major_class(cod) == COD_MAJOR_IMAGING)
            .unwrap_or(false)
}

/// Validate an RFCOMM channel number resolved through SDP.
#[cfg(any(target_os = "macos", windows, test))]
pub(crate) fn valid_channel(channel: u8) -> bool {
    (RFCOMM_CHANNEL_MIN..=RFCOMM_CHANNEL_MAX).contains(&channel)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn major_device_class_occupies_bits_8_to_12() {
        // Imaging major class 0x06 with a Printer minor class (0x20), plus
        // the "format type 1" bits 16..=17, as a full 24-bit CoD.
        let cod: u32 = 0x0001_0620;
        assert_eq!(cod_major_class(cod), COD_MAJOR_IMAGING);
        assert_eq!(cod_major_class(0), 0);
        assert_eq!(cod_major_class(0x00FF_FFFF), 0x1F);
    }

    #[test]
    fn filter_accepts_spp_or_imaging() {
        assert!(is_printer_candidate(true, None));
        assert!(is_printer_candidate(false, Some(0x0001_0620)));
        assert!(!is_printer_candidate(false, None));
        assert!(!is_printer_candidate(false, Some(0x0001_0120)));
    }

    #[test]
    fn channels_are_bounded_to_the_rfcomm_server_range() {
        assert!(!valid_channel(0));
        assert!(valid_channel(1));
        assert!(valid_channel(30));
        assert!(!valid_channel(31));
    }

    #[test]
    fn spp_uuid_matches_the_assigned_numbers_value() {
        // Assigned Numbers: base UUID 0000xxxx-0000-1000-8000-00805F9B34FB.
        assert_eq!(
            SPP_SERVICE_CLASS_UUID,
            0x0000_1101_0000_1000_8000_0080_5F9B_34FB
        );
    }

    #[test]
    fn spp_uuid16_is_the_service_class_prefix_of_the_base_uuid() {
        // Keeps the macOS short form in sync with the full Assigned Numbers
        // UUID; also gives the cfg(test)-gated const a use on every host so
        // the windows test build stays warning-free.
        assert_eq!(
            SPP_SERVICE_CLASS_UUID16,
            (SPP_SERVICE_CLASS_UUID >> 96) as u16
        );
    }
}
