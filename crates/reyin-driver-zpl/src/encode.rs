//! Raster band encodings for `^GF` graphic fields: hex, plus the Z64 `:Z64:`
//! data prefix carried inside an `A` field (`^GFA,…:Z64:…`). ACS is not a
//! `^GF` encoding in ZPL II (it belongs to `~DG`/`~DB`), so it is not offered.

use std::io::Write;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;

/// How band bytes are encoded inside a `^GF` field.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Compression {
    /// zlib-deflate, base64 and CRC-16 (`:Z64:`); the default.
    #[default]
    Z64,
    /// Plain hexadecimal, for clones that reject Z64.
    Hex,
}

impl Compression {
    /// Parse a `compression` driver option value.
    pub fn from_option(value: &str) -> Option<Self> {
        match value {
            "z64" => Some(Self::Z64),
            "hex" => Some(Self::Hex),
            _ => None,
        }
    }

    /// The `^GF` field kind letter: `A` for both hex and Z64 (ZPL II has no
    /// `Z64` or `ACS` field kind).
    pub fn field_kind(self) -> &'static str {
        "A"
    }

    /// Encode `data` (whole band, `rows * bytes_per_row` bytes) for a `^GF` field.
    pub fn encode(self, data: &[u8]) -> String {
        match self {
            Self::Z64 => encode_z64(data),
            Self::Hex => encode_hex(data),
        }
    }
}

/// Plain uppercase hex, two digits per byte.
fn encode_hex(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len() * 2);
    for b in data {
        out.push(char::from_digit(u32::from(b >> 4), 16).expect("nibble"));
        out.push(char::from_digit(u32::from(b & 0xF), 16).expect("nibble"));
    }
    out.make_ascii_uppercase();
    out
}

/// `:Z64:` + base64(zlib(data)) + `:` + CRC-16-CCITT (poly 0x1021, init
/// 0xFFFF, no reflection — the `CRC_16_IBM_3740` parameterization) of the
/// base64 text, as four uppercase hex digits.
fn encode_z64(data: &[u8]) -> String {
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder
        .write_all(data)
        .and_then(|()| encoder.finish())
        .map(|compressed| {
            let b64 = BASE64.encode(compressed);
            let crc = crc::Crc::<u16>::new(&crc::CRC_16_IBM_3740).checksum(b64.as_bytes());
            format!(":Z64:{b64}:{crc:04X}")
        })
        .expect("zlib encoder on a Vec cannot fail")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_is_uppercase_two_digits() {
        assert_eq!(encode_hex(&[0x00, 0xa5, 0xFF]), "00A5FF");
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn z64_round_trips_and_has_a_self_consistent_crc() {
        // The sim accepts `:Z64:eJxrAAAAgQCB:9639` for 0x88; our zlib stream may
        // differ but must inflate back to the input, and the CRC must be
        // CRC-16-CCITT (init 0xFFFF) over the base64 we actually send.
        let encoded = Compression::Z64.encode(&[0x88]);
        let body = encoded.strip_prefix(":Z64:").unwrap();
        let (b64, crc_text) = body.rsplit_once(':').unwrap();
        assert_eq!(crc_text.len(), 4);
        let expected = u16::from_str_radix(crc_text, 16).unwrap();
        let actual = crc::Crc::<u16>::new(&crc::CRC_16_IBM_3740).checksum(b64.as_bytes());
        assert_eq!(actual, expected);
        let compressed = BASE64.decode(b64).unwrap();
        let mut decoded = Vec::new();
        std::io::Read::read_to_end(
            &mut flate2::read::ZlibDecoder::new(compressed.as_slice()),
            &mut decoded,
        )
        .unwrap();
        assert_eq!(decoded, vec![0x88]);
    }
}
