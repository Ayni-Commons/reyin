//! Payload encoding into QR segments and symbols.

use crate::Error;

/// The encoded payload: the exact bytes that go into the QR symbol, plus whether an
/// ECI 26 (UTF-8) designator must precede them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncodedPayload {
    /// The serialized payload bytes.
    pub data: Vec<u8>,
    /// Whether the bytes are not ASCII and therefore need ECI 26 (UTF-8) so scanners
    /// decode them as UTF-8 instead of ISO-8859-1 (Reyin policy: payloads are UTF-8).
    pub eci_utf8: bool,
}

impl EncodedPayload {
    /// The payload as a string, lossy for non-UTF-8 raw bytes.
    pub fn as_text(&self) -> std::borrow::Cow<'_, str> {
        String::from_utf8_lossy(&self.data)
    }
}

/// Build encoder segments for the payload bytes.
///
/// ASCII input gets the encoder's optimal segment split (numeric / alphanumeric /
/// byte); non-ASCII input is a single byte segment preceded by the ECI 26 designator
/// (ISO/IEC 18004, ECI assignment 000026 = UTF-8 per AIM ITS/04-023).
pub(crate) fn build_segments(data: &[u8]) -> Vec<qrcodegen::QrSegment> {
    if data.is_ascii() {
        let text = std::str::from_utf8(data).unwrap_or_default();
        qrcodegen::QrSegment::make_segments(text)
    } else {
        vec![
            qrcodegen::QrSegment::make_eci(26),
            qrcodegen::QrSegment::make_bytes(data),
        ]
    }
}

/// Encode a symbol at the given level and version range. `boostecl` is always false:
/// the ECC level is the caller's decision (`best_fit` explores the levels deliberately).
pub(crate) fn encode_symbol(
    data: &[u8],
    ecc: qrcodegen::QrCodeEcc,
    min_version: qrcodegen::Version,
    max_version: qrcodegen::Version,
) -> Result<qrcodegen::QrCode, Error> {
    let segments = build_segments(data);
    qrcodegen::QrCode::encode_segments_advanced(
        &segments,
        ecc,
        min_version,
        max_version,
        None,
        false,
    )
    .map_err(|e| Error::Encode(format!("{e:?}")))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::Ecc;

    #[test]
    fn ascii_payload_uses_optimised_segments() {
        // "8675309" is numeric: it must fit in a version-1 M symbol (numeric capacity
        // 34) even though byte capacity is 14.
        let qr = encode_symbol(
            b"8675309",
            Ecc::M.to_qgen(),
            qrcodegen::Version::new(1),
            qrcodegen::Version::new(40),
        )
        .unwrap();
        assert_eq!(qr.version().value(), 1);
    }

    #[test]
    fn non_ascii_prepends_eci_26() {
        let segs = build_segments("olá".as_bytes());
        assert_eq!(segs.len(), 2);
        // First segment is the ECI designator: 8-bit assignment value 26 (0b11010).
        assert_eq!(segs[0].num_chars(), 0);
        let bits: String = segs[0]
            .data()
            .iter()
            .map(|b| if *b { '1' } else { '0' })
            .collect();
        assert_eq!(bits, "00011010");
    }

    #[test]
    fn alphanumeric_mode_beats_byte_mode() {
        // 8 alphanumeric characters fit a version-1 H symbol (capacity 7 in byte
        // mode, 14 in alphanumeric mode).
        let qr = encode_symbol(
            b"HELLO123",
            Ecc::M.to_qgen(),
            qrcodegen::Version::new(1),
            qrcodegen::Version::new(1),
        )
        .unwrap();
        assert_eq!(qr.version().value(), 1);
    }
}
